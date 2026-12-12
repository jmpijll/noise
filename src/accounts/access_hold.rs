//! Holds the read-state and staged-upload access triggers for the length of
//! one account command (`src/product/access_hold.sql`), so no trigger judges
//! access on a state halfway through the command, then drops what the
//! command's final state takes (`src/product/access_release.sql`).

use std::sync::LazyLock;

use anyhow::Result;
use rusqlite::Transaction;

const RELEASE_SQL: &str = include_str!("../product/access_release.sql");

/// The release statements, each prepared once per connection (cached).
static RELEASE: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    RELEASE_SQL
        .split(';')
        .filter(|sql| sql.lines().any(|line| !line.trim().is_empty() && !line.trim_start().starts_with("--")))
        .collect()
});

/// Puts the hold in place. False when there is nothing to hold (a store
/// without the access triggers) or a hold is already in place, whose owner
/// releases it.
pub(crate) fn hold(tx: &Transaction<'_>) -> Result<bool> {
    let installed: bool = tx
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'access_hold')",
        )?
        .query_row([], |r| r.get(0))?;
    if !installed {
        return Ok(false);
    }
    Ok(tx
        .prepare_cached("INSERT OR IGNORE INTO access_hold(held) VALUES (1)")?
        .execute([])?
        == 1)
}

/// Ends the hold `hold` put in place: the triggers act again, and the rows
/// the noted members and channels can no longer view go.
pub(crate) fn release(tx: &Transaction<'_>) -> Result<()> {
    tx.prepare_cached("DELETE FROM access_hold")?.execute([])?;
    let pending: bool = tx
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM access_pending)")?
        .query_row([], |r| r.get(0))?;
    if pending {
        for sql in RELEASE.iter() {
            tx.prepare_cached(sql)?.execute([])?;
        }
    }
    Ok(())
}
