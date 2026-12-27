use super::*;

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS members(
    id INTEGER PRIMARY KEY,
    display_name TEXT NOT NULL,
    rank TEXT NOT NULL CHECK(rank IN ('owner','moderator','member')),
    joined_at INTEGER NOT NULL,
    removed_at INTEGER,
    server_muted INTEGER NOT NULL DEFAULT 0 CHECK(server_muted IN (0,1))
);
CREATE UNIQUE INDEX IF NOT EXISTS members_one_owner ON members(rank) WHERE rank = 'owner';
CREATE INDEX IF NOT EXISTS members_active ON members(id) WHERE removed_at IS NULL;
CREATE TABLE IF NOT EXISTS accounts(
    member_id INTEGER PRIMARY KEY REFERENCES members(id),
    username TEXT NOT NULL UNIQUE COLLATE NOCASE,
    password_hash TEXT NOT NULL,
    recovery_hash BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS removed_sessions(
    token_hash BLOB PRIMARY KEY,
    member_id INTEGER,
    action TEXT,
    reason TEXT,
    actor_id INTEGER
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS sessions(
    token_hash BLOB PRIMARY KEY,
    member_id INTEGER NOT NULL REFERENCES members(id),
    created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS sessions_member ON sessions(member_id);
CREATE TABLE IF NOT EXISTS session_expiries(
    token_hash BLOB PRIMARY KEY REFERENCES sessions(token_hash) ON DELETE CASCADE,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS session_expiries_at ON session_expiries(expires_at);
CREATE TABLE IF NOT EXISTS workspace_presence(
    token_hash BLOB NOT NULL REFERENCES sessions(token_hash) ON DELETE CASCADE,
    client_id TEXT NOT NULL,
    seen_at INTEGER NOT NULL,
    voice_channel INTEGER REFERENCES channels(id) ON DELETE SET NULL,
    voice_join_seq INTEGER,
    PRIMARY KEY(token_hash, client_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS workspace_presence_seen ON workspace_presence(seen_at);
CREATE INDEX IF NOT EXISTS workspace_presence_channel_seen
    ON workspace_presence(voice_channel, seen_at, voice_join_seq)
    WHERE voice_channel IS NOT NULL;
CREATE INDEX IF NOT EXISTS workspace_presence_join_seq
    ON workspace_presence(voice_join_seq)
    WHERE voice_join_seq IS NOT NULL;
CREATE TABLE IF NOT EXISTS active_member_clients(
    member_id INTEGER PRIMARY KEY REFERENCES members(id) ON DELETE CASCADE,
    token_hash BLOB NOT NULL REFERENCES sessions(token_hash) ON DELETE CASCADE,
    client_id TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    voice_id TEXT,
    voice_mode TEXT
);
CREATE INDEX IF NOT EXISTS active_member_clients_updated
    ON active_member_clients(updated_at);
CREATE TABLE IF NOT EXISTS resets(
    member_id INTEGER PRIMARY KEY REFERENCES members(id),
    code_hash BLOB NOT NULL UNIQUE,
    expires_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS invites(
    id INTEGER PRIMARY KEY,
    token_hash BLOB NOT NULL UNIQUE,
    creator_id INTEGER REFERENCES members(id),
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    max_uses INTEGER CHECK(max_uses IS NULL OR max_uses >= 1),
    uses INTEGER NOT NULL DEFAULT 0 CHECK(max_uses IS NULL OR uses <= max_uses),
    revoked_at INTEGER,
    grants_owner INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS joins(
    secret_hash BLOB PRIMARY KEY,
    invite_id INTEGER NOT NULL REFERENCES invites(id),
    member_id INTEGER NOT NULL REFERENCES members(id),
    created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS channels(
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('text','voice')),
    private INTEGER NOT NULL DEFAULT 0 CHECK(private IN (0,1)),
    topic TEXT CHECK(topic IS NULL OR length(topic) <= 120),
    position INTEGER NOT NULL DEFAULT 0
);
INSERT OR IGNORE INTO channels(id, name, kind, private, position)
    VALUES (1, 'general', 'text', 0, 0), (2, 'voice', 'voice', 0, 1);
CREATE TABLE IF NOT EXISTS roles(
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE,
    color TEXT,
    position INTEGER NOT NULL DEFAULT 1,
    permissions INTEGER NOT NULL DEFAULT 0,
    is_everyone INTEGER NOT NULL DEFAULT 0 CHECK(is_everyone IN (0,1)),
    builtin TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS roles_one_everyone
    ON roles(is_everyone)
    WHERE is_everyone = 1;
CREATE UNIQUE INDEX IF NOT EXISTS roles_builtin_unique
    ON roles(builtin)
    WHERE builtin IS NOT NULL;
CREATE TABLE IF NOT EXISTS member_roles(
    role_id INTEGER NOT NULL REFERENCES roles(id) ON DELETE CASCADE,
    member_id INTEGER NOT NULL REFERENCES members(id),
    PRIMARY KEY(role_id, member_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS member_roles_member ON member_roles(member_id);
CREATE TABLE IF NOT EXISTS sections(
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE,
    position INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS channel_sections(
    channel_id INTEGER PRIMARY KEY REFERENCES channels(id) ON DELETE CASCADE,
    section_id INTEGER NOT NULL REFERENCES sections(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS channel_sections_section ON channel_sections(section_id);
CREATE TABLE IF NOT EXISTS channel_overrides(
    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    target_type TEXT NOT NULL CHECK(target_type IN ('role','member')),
    target_id INTEGER NOT NULL,
    allow_bits INTEGER NOT NULL DEFAULT 0,
    deny_bits INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(channel_id, target_type, target_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS channel_overrides_target ON channel_overrides(target_type, target_id);
CREATE TABLE IF NOT EXISTS section_overrides(
    section_id INTEGER NOT NULL REFERENCES sections(id) ON DELETE CASCADE,
    target_type TEXT NOT NULL CHECK(target_type IN ('role','member')),
    target_id INTEGER NOT NULL,
    allow_bits INTEGER NOT NULL DEFAULT 0,
    deny_bits INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(section_id, target_type, target_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS section_overrides_target ON section_overrides(target_type, target_id);
CREATE TABLE IF NOT EXISTS bans(
    id INTEGER PRIMARY KEY,
    member_id INTEGER NOT NULL UNIQUE REFERENCES members(id),
    display_name TEXT NOT NULL,
    username TEXT COLLATE NOCASE,
    password_hash TEXT,
    recovery_hash BLOB,
    banned_by INTEGER REFERENCES members(id),
    reason TEXT,
    banned_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS bans_username ON bans(username) WHERE username IS NOT NULL;
CREATE TABLE IF NOT EXISTS member_devices(
    member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    device_hash BLOB NOT NULL,
    PRIMARY KEY(member_id, device_hash)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS ban_devices(
    member_id INTEGER NOT NULL REFERENCES bans(member_id) ON DELETE CASCADE,
    device_hash BLOB NOT NULL,
    PRIMARY KEY(member_id, device_hash)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS ban_devices_hash ON ban_devices(device_hash);
CREATE TABLE IF NOT EXISTS channel_delete_tokens(
    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    actor_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    token_hash BLOB NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY(channel_id, actor_id)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS schema_migrations(
    name TEXT PRIMARY KEY
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS member_avatars(
    member_id INTEGER PRIMARY KEY REFERENCES members(id) ON DELETE CASCADE,
    digest TEXT NOT NULL,
    rgba BLOB NOT NULL CHECK(length(rgba) = 4096),
    image_content_type TEXT,
    image_data BLOB CHECK(image_data IS NULL OR length(image_data) <= 262144)
);
CREATE TABLE IF NOT EXISTS member_profiles(
    member_id INTEGER PRIMARY KEY REFERENCES members(id) ON DELETE CASCADE,
    bio TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS channel_icons(
    channel_id INTEGER PRIMARY KEY REFERENCES channels(id) ON DELETE CASCADE,
    digest TEXT NOT NULL,
    rgba BLOB NOT NULL CHECK(length(rgba) = 4096)
);
CREATE TABLE IF NOT EXISTS dm_channels(
    channel_id INTEGER PRIMARY KEY REFERENCES channels(id) ON DELETE CASCADE,
    member_a INTEGER NOT NULL REFERENCES members(id),
    member_b INTEGER NOT NULL REFERENCES members(id),
    UNIQUE(member_a, member_b)
);
CREATE INDEX IF NOT EXISTS dm_channels_a ON dm_channels(member_a);
CREATE INDEX IF NOT EXISTS dm_channels_b ON dm_channels(member_b);
CREATE TABLE IF NOT EXISTS server_emojis(
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE,
    content_type TEXT NOT NULL,
    digest TEXT NOT NULL,
    data BLOB NOT NULL CHECK(length(data) <= 131072),
    created_by INTEGER REFERENCES members(id),
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS soundboard_clips(
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    emoji TEXT NOT NULL DEFAULT '🔊',
    duration_ms INTEGER NOT NULL DEFAULT 0,
    volume INTEGER NOT NULL DEFAULT 100 CHECK(volume BETWEEN 1 AND 200),
    frame_count INTEGER NOT NULL DEFAULT 0,
    size_bytes INTEGER NOT NULL DEFAULT 0,
    committed INTEGER NOT NULL DEFAULT 0 CHECK(committed IN (0,1)),
    uploaded_by INTEGER REFERENCES members(id),
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS server_profile(
    id INTEGER PRIMARY KEY CHECK(id = 1),
    name TEXT,
    icon_content_type TEXT,
    icon_digest TEXT,
    icon_data BLOB CHECK(icon_data IS NULL OR length(icon_data) <= 65536)
);
CREATE TABLE IF NOT EXISTS soundboard_chunks(
    clip_id INTEGER NOT NULL REFERENCES soundboard_clips(id) ON DELETE CASCADE,
    chunk_index INTEGER NOT NULL,
    data BLOB NOT NULL,
    PRIMARY KEY(clip_id, chunk_index)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS voice_invites(
    id INTEGER PRIMARY KEY,
    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    inviter_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    target_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    require_inviter_in_channel INTEGER NOT NULL DEFAULT 1 CHECK(require_inviter_in_channel IN (0,1)),
    offline INTEGER NOT NULL DEFAULT 0 CHECK(offline IN (0,1))
);
CREATE INDEX IF NOT EXISTS voice_invites_target ON voice_invites(target_id, expires_at_ms);
CREATE INDEX IF NOT EXISTS voice_invites_inviter ON voice_invites(inviter_id, channel_id);
";

/// Create tables (idempotent), seed a fresh store, and set per-connection pragmas.
/// Refuses pre-rc.5 databases cleanly inside the transaction without half-migrating.
pub fn schema(db: &Connection) -> Result<()> {
    db.busy_timeout(Duration::from_secs(10))?;
    db.pragma_update(None, "foreign_keys", true)?;
    // In-memory databases report "memory"; file databases switch to WAL.
    let _: String = db.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    verify_existing_schema(&tx)?;
    tx.execute_batch(SCHEMA)?;
    // Older stores have only the account-wide active client columns.
    if !tx.query_row::<bool, _, _>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('active_member_clients') WHERE name='voice_id')",
        [], |r| r.get(0),
    )? {
        tx.execute_batch(
            "ALTER TABLE active_member_clients ADD COLUMN voice_id TEXT;
             ALTER TABLE active_member_clients ADD COLUMN voice_mode TEXT;",
        )?;
    }
    seed_fresh_store(&tx)?;
    ensure_private_channel_overrides(&tx)?;
    tx.execute_batch(PERMISSION_GENERATION_SCHEMA)?;
    tx.commit()?;
    Ok(())
}

/// The permission state's generation (`permissions::permission_generation`):
/// every insert, delete or resolution-relevant update of a table channel
/// permission resolution reads gives it a new random value in the same
/// transaction, whoever writes (this host, another process, raw SQL), so the
/// host's `PermissionCache` can never answer from a superseded state. Random
/// rather than counted, so a rolled-back change never reuses a value that a
/// later, different change could commit. Installed after the schema and the
/// built-in role seed, in the same transaction.
pub(super) const PERMISSION_GENERATION_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS permission_generation(
    id INTEGER PRIMARY KEY CHECK(id = 1),
    generation INTEGER NOT NULL
);
INSERT OR IGNORE INTO permission_generation(id, generation) VALUES (1, random());
CREATE TRIGGER IF NOT EXISTS permission_generation_members_ins AFTER INSERT ON members
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_members_del AFTER DELETE ON members
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_members_upd
AFTER UPDATE OF id, rank, removed_at ON members
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_roles_ins AFTER INSERT ON roles
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_roles_del AFTER DELETE ON roles
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_roles_upd
AFTER UPDATE OF id, permissions, is_everyone ON roles
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_member_roles_ins AFTER INSERT ON member_roles
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_member_roles_del AFTER DELETE ON member_roles
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_member_roles_upd AFTER UPDATE ON member_roles
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_channels_ins AFTER INSERT ON channels
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_channels_del AFTER DELETE ON channels
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_channels_upd AFTER UPDATE OF id ON channels
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_sections_ins AFTER INSERT ON sections
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_sections_del AFTER DELETE ON sections
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_sections_upd AFTER UPDATE OF id ON sections
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_channel_sections_ins AFTER INSERT ON channel_sections
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_channel_sections_del AFTER DELETE ON channel_sections
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_channel_sections_upd AFTER UPDATE ON channel_sections
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_channel_overrides_ins AFTER INSERT ON channel_overrides
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_channel_overrides_del AFTER DELETE ON channel_overrides
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_channel_overrides_upd AFTER UPDATE ON channel_overrides
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_section_overrides_ins AFTER INSERT ON section_overrides
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_section_overrides_del AFTER DELETE ON section_overrides
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_section_overrides_upd AFTER UPDATE ON section_overrides
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_dm_channels_ins AFTER INSERT ON dm_channels
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_dm_channels_del AFTER DELETE ON dm_channels
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS permission_generation_dm_channels_upd AFTER UPDATE ON dm_channels
BEGIN UPDATE permission_generation SET generation = random() WHERE id = 1; END;
";

/// Refuse pre-rc.5 account databases before running any DDL so an old store is
/// never half-migrated. Fresh databases (none of these tables yet) pass through.
fn verify_existing_schema(tx: &Transaction<'_>) -> Result<()> {
    const REQUIRED_COLUMNS: &[(&str, &str)] = &[
        ("channels", "topic"),
        ("channels", "position"),
        ("sections", "position"),
        ("members", "server_muted"),
        ("removed_sessions", "member_id"),
        ("removed_sessions", "action"),
        ("removed_sessions", "reason"),
        ("removed_sessions", "actor_id"),
        ("roles", "color"),
        ("roles", "position"),
        ("roles", "permissions"),
        ("roles", "is_everyone"),
        ("roles", "builtin"),
        ("bans", "recovery_hash"),
        ("workspace_presence", "voice_join_seq"),
        ("member_avatars", "image_content_type"),
        ("member_avatars", "image_data"),
    ];
    let mut tables = std::collections::HashSet::new();
    let mut cols = std::collections::HashSet::new();
    {
        let mut stmt = tx.prepare(
            "SELECT m.name, c.name
             FROM sqlite_master m, pragma_table_info(m.name) c
             WHERE m.type = 'table'
               AND m.name IN (
                   'members', 'channels', 'sections', 'removed_sessions',
                   'roles', 'bans', 'workspace_presence', 'member_avatars',
                   'schema_migrations'
               )",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let table: String = row.get(0)?;
            let col: String = row.get(1)?;
            tables.insert(table.clone());
            cols.insert((table, col));
        }
    }
    if tables.is_empty() {
        return Ok(());
    }
    anyhow::ensure!(
        tables.contains("schema_migrations"),
        "unsupported pre-rc.5 Noise database: missing schema_migrations table (upgrade through rc.5/rc.6 or start a fresh store)"
    );
    for marker in ["rc4_roles_permissions", "rc4_default_create_perms"] {
        let present: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE name = ?1)",
            [marker],
            |r| r.get(0),
        )?;
        anyhow::ensure!(
            present,
            "unsupported pre-rc.5 Noise database: missing migration marker '{marker}' (upgrade through rc.5/rc.6 or start a fresh store)"
        );
    }
    for &(table, col) in REQUIRED_COLUMNS {
        if tables.contains(table) && !cols.contains(&(table.to_owned(), col.to_owned())) {
            anyhow::bail!(
                "unsupported pre-rc.5 Noise database: missing column {table}.{col} (upgrade through rc.5/rc.6 or start a fresh store)"
            );
        }
    }
    Ok(())
}

/// Seed the built-in `everyone` and `Moderator` roles and the rc.4/rc.5
/// `schema_migrations` markers on a fresh store so a fresh rc.7 database
/// matches an rc.6 store.
fn seed_fresh_store(tx: &Transaction<'_>) -> Result<()> {
    let seeded: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE name = 'rc4_roles_permissions')",
        [],
        |r| r.get(0),
    )?;
    if seeded {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO roles(name, color, position, permissions, is_everyone, builtin)
         VALUES ('everyone', NULL, 0, ?1, 1, 'everyone')",
        [DEFAULT_EVERYONE_PERMISSIONS as i64],
    )?;
    tx.execute(
        "INSERT INTO roles(name, color, position, permissions, is_everyone, builtin)
         VALUES ('Moderator', NULL, 1, ?1, 0, 'moderator')",
        [DEFAULT_MODERATOR_PERMISSIONS as i64],
    )?;
    tx.execute(
        "INSERT INTO schema_migrations(name) VALUES ('rc4_roles_permissions'), ('rc4_default_create_perms')",
        [],
    )?;
    Ok(())
}

/// Invariant guard: ensure any non-DM channel marked `private = 1` without an
/// `everyone` override row denies `view_channels` to `everyone`.
fn ensure_private_channel_overrides(tx: &Transaction<'_>) -> Result<()> {
    let everyone_id: i64 = tx
        .query_row("SELECT id FROM roles WHERE is_everyone = 1", [], |r| r.get(0))
        .optional()?
        .ok_or_else(|| {
            anyhow::anyhow!(
                "unsupported Noise database: missing built-in everyone role (upgrade through rc.5/rc.6 or start a fresh store)"
            )
        })?;
    // Checked first: preparing the INSERT compiles the access triggers on
    // channel_overrides, which most starts have no row for.
    let unguarded_private: bool = tx.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM channels c
             WHERE c.private = 1
               AND c.id NOT IN (SELECT channel_id FROM dm_channels)
               AND NOT EXISTS (
                   SELECT 1 FROM channel_overrides o
                   WHERE o.channel_id = c.id AND o.target_type = 'role' AND o.target_id = ?1
               ))",
        [everyone_id],
        |r| r.get(0),
    )?;
    if unguarded_private {
        tx.execute(
            "INSERT OR IGNORE INTO channel_overrides(channel_id, target_type, target_id, allow_bits, deny_bits)
             SELECT c.id, 'role', ?1, 0, ?2
             FROM channels c
             WHERE c.private = 1
               AND c.id NOT IN (SELECT channel_id FROM dm_channels)
               AND NOT EXISTS (
                   SELECT 1 FROM channel_overrides o
                   WHERE o.channel_id = c.id AND o.target_type = 'role' AND o.target_id = ?1
               )",
            params![everyone_id, PERM_VIEW_CHANNELS as i64],
        )?;
    }
    Ok(())
}

/// Local operator only: on a server with no members, issue a single-use owner
/// invite valid for 24 hours. Running it again before it is redeemed revokes
/// the previous owner invite.
pub fn bootstrap(db: &mut Connection) -> Result<Value> {
    bootstrap_if_empty(db, |_| Ok(true))?.ok_or_else(|| Denied::Conflict("already_bootstrapped").into())
}

/// Check and rotate under the same write lock as an invite redemption.
pub(crate) fn bootstrap_if_empty(
    db: &mut Connection,
    eligible: impl FnOnce(&Transaction<'_>) -> Result<bool>,
) -> Result<Option<Value>> {
    let tx = begin(db)?;
    if tx.query_row("SELECT EXISTS(SELECT 1 FROM members)", [], |r| r.get(0))?
        || !eligible(&tx)?
    {
        return Ok(None);
    }
    let now = now();
    tx.execute(
        "UPDATE invites SET revoked_at = ?1 WHERE grants_owner = 1 AND revoked_at IS NULL",
        [now],
    )?;
    let token = random_token()?;
    let expires_at = now + OWNER_INVITE_TTL;
    tx.execute(
        "INSERT INTO invites(token_hash, creator_id, created_at, expires_at, max_uses, grants_owner)
         VALUES (?1, NULL, ?2, ?3, 1, 1)",
        params![hash(INVITE, &token), now, expires_at],
    )?;
    let invite_id = tx.last_insert_rowid();
    tx.commit()?;
    Ok(Some(json!({"invite_id": invite_id, "invite": token, "expires_at": expires_at, "max_uses": 1})))
}

/// Keep publication and later rotations mutually exclusive.
pub fn publish_if_current(db: &mut Connection, claim: &Value, publish: impl FnOnce()) -> Result<bool> {
    use anyhow::Context;
    // Take the same immediate lock as bootstrap and join. Recheck after
    // startup work, then hold the lock until the complete block is flushed.
    let tx = begin(db)?;
    let current: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM invites WHERE id=?1 AND token_hash=?2
          AND grants_owner=1 AND revoked_at IS NULL AND expires_at>?3 AND uses=0)
          AND NOT EXISTS(SELECT 1 FROM members)",
        params![
            claim["invite_id"].as_i64().context("missing owner invite id")?,
            hash(INVITE, claim["invite"].as_str().context("missing owner invite")?),
            now()
        ],
        |r| r.get(0),
    )?;
    if !current {
        return Ok(false);
    }
    publish();
    std::io::Write::flush(&mut std::io::stdout())?;
    tx.commit()?;
    Ok(true)
}

#[test]
fn a_manual_rotation_before_publication_suppresses_the_old_link() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("noise.sqlite3");
    let mut starting = Connection::open(&path)?;
    schema(&starting)?;
    let prior = bootstrap(&mut starting)?;
    let mut operator = Connection::open(&path)?;
    let latest = bootstrap(&mut operator)?;
    let mut printed = false;
    assert!(!publish_if_current(&mut starting, &prior, || printed = true)?);
    assert!(!printed);
    operator.busy_timeout(std::time::Duration::ZERO)?;
    assert!(publish_if_current(&mut starting, &latest, || {
        assert!(bootstrap(&mut operator).is_err(), "manual rotation must wait for output");
        printed = true;
    })?);
    assert!(printed);
    assert!(bootstrap(&mut operator).is_ok());
    Ok(())
}
