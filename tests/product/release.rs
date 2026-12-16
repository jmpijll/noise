//! WP14 release sweep: host lifecycle regressions (WP4 items 1–3).
use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::SeqCst},
};

/// Block the calling (serve) thread until `release`, bounded.
fn hold(release: &AtomicBool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !release.load(SeqCst) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Serve `dir` on a fresh endpoint in a task, without waiting for it.
fn spawn_serve(
    dir: &Path,
    hooks: product::PresenceHooks,
) -> Result<(Endpoint, JoinHandle<Result<()>>)> {
    let endpoint = transport::server("127.0.0.1:0".parse()?, identity::server_config(dir)?)?;
    let serving = endpoint.clone();
    let owned = dir.to_path_buf();
    let task =
        tokio::spawn(async move { product::serve_with_hooks(serving, &owned, None, hooks).await });
    Ok((endpoint, task))
}

/// Poll until `done` holds (bounded by `within`).
async fn until(within: Duration, mut done: impl FnMut() -> Result<bool>) -> Result<()> {
    let deadline = Instant::now() + within;
    while !done()? {
        ensure!(Instant::now() < deadline, "condition not reached in {within:?}");
        sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

/// WP14 items 1 and 3. A restarted host holds `host.lock` while its store
/// waits for the SQLite write lock (`STARTUP_DB_BUSY_WAIT`, a straggler of
/// the last host). The last host's `admin.port` names a dead port: an
/// operator stop sent then must reach the new host once it is up, so the
/// lock is free afterwards (the WP4 probe's "lock eventually free=false" was
/// this: its restarted host never got the stop).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_operator_stop_reaches_a_restarting_host_not_the_last_port() -> Result<()> {
    bounded(async {
        let (_temp, dir, _invite) = bootstrap()?;
        let first = Host::start(&dir, None).await?;
        let old_port = std::fs::read_to_string(dir.join("admin.port"))?;
        ok(product::local_admin(&dir, json!({"op": "stop"})).await?);
        timeout(WAIT, first.task).await.context("first host did not stop")???;
        ensure!(!product::host_running(&dir)?, "first host kept its lock");

        // Another writer holds SQLite's write lock: the next host's store
        // waits for it with `host.lock` already held.
        let mut db = rusqlite::Connection::open(dir.join("noise.sqlite3"))?;
        let writer = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // host_running probes by taking the same nonblocking lock as startup.
        // Wait for the host to take it first so our probe cannot win that race.
        let locked = Arc::new(AtomicBool::new(false));
        let hooks = product::PresenceHooks::default().with_startup({
            let locked = locked.clone();
            Arc::new(move |point: &'static str, _: &Path| {
                if point == "locked" {
                    locked.store(true, SeqCst);
                }
            })
        });
        let (endpoint, task) = spawn_serve(&dir, hooks)?;
        until(WAIT, || Ok(locked.load(SeqCst))).await?;
        ensure!(product::host_running(&dir)?, "the restarting host holds no lock");
        // The lock is taken just before the stale port is removed.
        until(WAIT, || {
            Ok(std::fs::read_to_string(dir.join("admin.port")).ok().as_deref()
                != Some(old_port.as_str()))
        })
        .await
        .context("the restarting host kept the last host's port")?;
        let owned = dir.clone();
        let stop = tokio::spawn(async move {
            product::local_admin(&owned, json!({"op": "stop"})).await
        });
        sleep(Duration::from_millis(700)).await;
        writer.rollback()?;
        drop(db);
        let stopped = timeout(Duration::from_secs(20), stop)
            .await
            .context("operator stop never answered")???;
        assert_eq!(ok(stopped)["state"], "stopping");
        timeout(WAIT, task).await.context("restarted host did not stop")???;
        drop(endpoint);
        ensure!(
            !product::host_running(&dir)?,
            "host.lock still held after the restarted host stopped"
        );
        Ok(())
    })
    .await
}

/// WP14 items 1 and 3 (round 2). An operator stop that read the last host's
/// `admin.port` after a restarting host took `host.lock`, but before that host
/// removed the stale file, still reaches the restarted host: its failed
/// connect is retried against the port read again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_that_read_the_dead_port_still_reaches_the_restarting_host() -> Result<()> {
    bounded(async {
        let (_temp, dir, _invite) = bootstrap()?;
        // The last host's port: nothing listens on it now.
        let dead = std::net::UdpSocket::bind("127.0.0.1:0")?.local_addr()?.port();
        std::fs::write(dir.join("admin.port"), dead.to_string())?;
        let locked = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let hooks = product::PresenceHooks::default().with_startup({
            let (locked, release) = (locked.clone(), release.clone());
            Arc::new(move |point: &'static str, _: &Path| {
                if point == "locked" {
                    locked.store(true, SeqCst);
                    hold(&release);
                }
            })
        });
        let (endpoint, task) = spawn_serve(&dir, hooks)?;
        until(WAIT, || Ok(locked.load(SeqCst))).await?;
        ensure!(product::host_running(&dir)?, "the paused host holds no lock");
        let owned = dir.clone();
        let stop = tokio::spawn(async move {
            product::local_admin(&owned, json!({"op": "stop"})).await
        });
        // The stop reads the dead port while the host is paused.
        sleep(Duration::from_millis(500)).await;
        ensure!(
            std::fs::read_to_string(dir.join("admin.port"))? == dead.to_string(),
            "the paused host already removed the dead port"
        );
        release.store(true, SeqCst);
        let stopped = timeout(Duration::from_secs(30), stop)
            .await
            .context("operator stop never answered")???;
        assert_eq!(ok(stopped)["state"], "stopping");
        timeout(WAIT, task).await.context("restarted host did not stop")???;
        drop(endpoint);
        ensure!(
            !product::host_running(&dir)?,
            "host.lock still held after the restarted host stopped"
        );
        Ok(())
    })
    .await
}

/// WP14 round 3. Port polling and connecting share one 15 s deadline
/// (`ADMIN_PORT_WAIT`). A starting host holds `host.lock` and names a dead
/// port that never answers (a silent socket). In one directory the port is
/// withdrawn late in the window and none is published; in the other it stays
/// for the whole window, so a connect starts with less than its 2 s left.
/// Both operator attempts end by the deadline, with one poll tick of slack,
/// and fail (no command was sent). Round 2 restarted the wait for the port
/// after a connect failed (about 30 s) and gave the last connect a full 2 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_operator_retry_spends_one_deadline() -> Result<()> {
    const WINDOW: Duration = Duration::from_secs(15);
    async fn attempt(withdraw_after: Option<Duration>) -> Result<Duration> {
        let (_temp, dir, _invite) = bootstrap()?;
        // The starting host: it holds the lock and has not published a port.
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("host.lock"))?;
        lock.try_lock()?;
        // The last host's port: bound, so it stays silent instead of refusing.
        let silent = std::net::UdpSocket::bind("127.0.0.1:0")?;
        std::fs::write(dir.join("admin.port"), silent.local_addr()?.port().to_string())?;
        let begun = Instant::now();
        let owned = dir.clone();
        let stop = tokio::spawn(async move {
            product::local_admin(&owned, json!({"op": "stop"})).await
        });
        if let Some(after) = withdraw_after {
            sleep(after).await;
            std::fs::remove_file(dir.join("admin.port"))?;
        }
        let ended = timeout(Duration::from_secs(40), stop)
            .await
            .context("the operator attempt never ended")??;
        let took = begun.elapsed();
        ensure!(ended.is_err(), "a dead port answered: {ended:?}");
        drop((lock, silent));
        Ok(took)
    }
    // A loaded machine delays every wake-up: the slack past the deadline is
    // one poll tick plus twice the worst wake-up lag a 10 ms timer saw while
    // the attempts ran, under 2 s: two deadlines (about 30 s) or a full extra
    // connect (2 s) stay beyond it.
    let lag = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let probe = tokio::spawn({
        let lag = lag.clone();
        async move {
            loop {
                let timer = Instant::now();
                sleep(Duration::from_millis(10)).await;
                let late = timer.elapsed().saturating_sub(Duration::from_millis(10));
                lag.fetch_max(late.as_millis() as u64, SeqCst);
            }
        }
    });
    let (withdrawn, kept) = tokio::join!(
        attempt(Some(Duration::from_secs(13))),
        attempt(None)
    );
    probe.abort();
    let slack = (Duration::from_millis(500) + Duration::from_millis(lag.load(SeqCst)) * 2)
        .min(Duration::from_millis(1900));
    for (case, took) in [("withdrawn at 13 s", withdrawn?), ("kept", kept?)] {
        ensure!(
            took <= WINDOW + slack,
            "{case}: the operator attempt took {took:?}, past its {WINDOW:?} deadline (slack {slack:?})"
        );
        ensure!(took >= WINDOW - Duration::from_millis(100), "{case}: gave up early after {took:?}");
    }
    Ok(())
}

/// WP14 item 2. A host whose `admin.port` cannot be written fails to start
/// with nothing left running: its web listener is not serving and
/// `host.lock` is free when `serve` returns. The write is blocked after
/// startup removed the stale file, right before the port is published
/// (round 2: a directory placed before `serve` made stale-file removal fail
/// first, so the publish order went untested).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_admin_port_write_leaves_nothing_running() -> Result<()> {
    bounded(async {
        let (_temp, dir, _invite) = bootstrap()?;
        let http = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        let listening = Arc::new(AtomicBool::new(false));
        let hooks = product::PresenceHooks::default()
            .with_web(noise_relay::web::WebConfig::new(Some(http), None))
            .with_startup({
                let listening = listening.clone();
                Arc::new(move |point: &'static str, dir: &Path| {
                    if point == "admin_port" {
                        // The web listener is bound by now.
                        let bound =
                            std::net::TcpStream::connect_timeout(&http, Duration::from_secs(2))
                                .is_ok();
                        listening.store(bound, SeqCst);
                        // A directory where the file goes makes the write fail.
                        std::fs::create_dir(dir.join("admin.port")).unwrap();
                        std::fs::write(dir.join("admin.port").join("blocker"), b"x").unwrap();
                    }
                })
            });
        let (endpoint, task) = spawn_serve(&dir, hooks)?;
        let served = timeout(WAIT, task).await.context("serve never returned")??;
        ensure!(served.is_err(), "serve started over a blocked admin.port");
        ensure!(
            listening.load(SeqCst),
            "startup never reached the port publication with its web listener bound"
        );
        drop(endpoint);
        ensure!(
            std::net::TcpStream::connect_timeout(&http, Duration::from_secs(2)).is_err(),
            "the web listener still serves after a failed start"
        );
        ensure!(
            !product::host_running(&dir)?,
            "host.lock held after a failed start"
        );
        Ok(())
    })
    .await
}

/// A v1.4.4 (`5545626`) database must be refused cleanly by preflight,
/// `open_store`, and host startup in rc.7+, without half-migrating or altering
/// any tables or rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn v1_4_4_database_is_refused_cleanly() -> Result<()> {
    bounded(async {
        use ring::digest::{SHA256, digest};

        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("state");
        identity::initialize(&dir)?;

        let session_hash = |token: &str| -> Vec<u8> {
            let mut input = Vec::from(&b"noise/session\0"[..]);
            input.extend_from_slice(token.as_bytes());
            digest(&SHA256, &input).as_ref().to_vec()
        };
        let sha256_hex = |bytes: &[u8]| -> String {
            digest(&SHA256, bytes)
                .as_ref()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect()
        };

        let owner_tok = "O".repeat(43);
        let member_tok = "M".repeat(43);
        let attachment_bytes = b"hello v1.4.4 attachment bytes".to_vec();
        let attachment_sha = sha256_hex(&attachment_bytes);
        let dm_stage_bytes = b"in-progress dm upload".to_vec();
        let legacy_rgba: Vec<u8> = (0..4096).map(|i| ((i * 7) % 251) as u8).collect();
        let legacy_digest = {
            use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
            URL_SAFE_NO_PAD.encode(digest(&SHA256, &legacy_rgba).as_ref())
        };
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis() as i64;
        let pre_ms = now_ms - 60_000;

        // Build an exact v1.4.4 (`5545626`) SQLite database (`user_version = 0`):
        // no `channels.topic`, no `workspace_presence.voice_join_seq`, no
        // `server_profile`, no `history_config.{read_since_ms,threads_since_ms}`,
        // no `history_messages.{kind,meta,changed_seq,thread_root_seq}`, no FTS5
        // `history_search`, no WP4/WP6/WP7/WP12 tables, and the v1.4.4
        // `inaccessible_staged_uploads` view.
        {
            let db = rusqlite::Connection::open(dir.join("noise.sqlite3"))?;
            db.pragma_update(None, "foreign_keys", true)?;
            let _: String = db.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
            db.execute_batch(
                "CREATE TABLE members(
                    id INTEGER PRIMARY KEY,
                    display_name TEXT NOT NULL,
                    rank TEXT NOT NULL CHECK(rank IN ('owner','moderator','member')),
                    joined_at INTEGER NOT NULL,
                    removed_at INTEGER
                );
                CREATE UNIQUE INDEX members_one_owner ON members(rank) WHERE rank = 'owner';
                CREATE TABLE accounts(
                    member_id INTEGER PRIMARY KEY REFERENCES members(id),
                    username TEXT NOT NULL UNIQUE COLLATE NOCASE,
                    password_hash TEXT NOT NULL,
                    recovery_hash BLOB NOT NULL
                );
                CREATE TABLE removed_sessions(token_hash BLOB PRIMARY KEY) WITHOUT ROWID;
                CREATE TABLE sessions(
                    token_hash BLOB PRIMARY KEY,
                    member_id INTEGER NOT NULL REFERENCES members(id),
                    created_at INTEGER NOT NULL
                ) WITHOUT ROWID;
                CREATE INDEX sessions_member ON sessions(member_id);
                CREATE TABLE workspace_presence(
                    token_hash BLOB NOT NULL REFERENCES sessions(token_hash) ON DELETE CASCADE,
                    client_id TEXT NOT NULL,
                    seen_at INTEGER NOT NULL,
                    voice_channel INTEGER REFERENCES channels(id) ON DELETE SET NULL,
                    PRIMARY KEY(token_hash, client_id)
                ) WITHOUT ROWID;
                CREATE INDEX workspace_presence_seen ON workspace_presence(seen_at);
                CREATE INDEX workspace_presence_channel ON workspace_presence(voice_channel) WHERE voice_channel IS NOT NULL;
                CREATE TABLE active_member_clients(
                    member_id INTEGER PRIMARY KEY REFERENCES members(id) ON DELETE CASCADE,
                    token_hash BLOB NOT NULL REFERENCES sessions(token_hash) ON DELETE CASCADE,
                    client_id TEXT NOT NULL,
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE resets(
                    member_id INTEGER PRIMARY KEY REFERENCES members(id),
                    code_hash BLOB NOT NULL UNIQUE,
                    expires_at INTEGER NOT NULL
                );
                CREATE TABLE invites(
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
                CREATE TABLE joins(
                    secret_hash BLOB PRIMARY KEY,
                    invite_id INTEGER NOT NULL REFERENCES invites(id),
                    member_id INTEGER NOT NULL REFERENCES members(id),
                    created_at INTEGER NOT NULL
                ) WITHOUT ROWID;
                CREATE TABLE channels(
                    id INTEGER PRIMARY KEY,
                    name TEXT NOT NULL,
                    kind TEXT NOT NULL CHECK(kind IN ('text','voice')),
                    private INTEGER NOT NULL DEFAULT 0 CHECK(private IN (0,1))
                );
                INSERT INTO channels(id, name, kind, private)
                    VALUES (1, 'general', 'text', 0), (2, 'voice', 'voice', 0);
                CREATE TABLE roles(
                    id INTEGER PRIMARY KEY,
                    name TEXT NOT NULL UNIQUE COLLATE NOCASE
                );
                CREATE TABLE member_roles(
                    role_id INTEGER NOT NULL REFERENCES roles(id) ON DELETE CASCADE,
                    member_id INTEGER NOT NULL REFERENCES members(id),
                    PRIMARY KEY(role_id, member_id)
                ) WITHOUT ROWID;
                CREATE INDEX member_roles_member ON member_roles(member_id);
                CREATE TABLE channel_grants(
                    role_id INTEGER NOT NULL REFERENCES roles(id) ON DELETE CASCADE,
                    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
                    PRIMARY KEY(role_id, channel_id)
                ) WITHOUT ROWID;
                CREATE INDEX channel_grants_channel ON channel_grants(channel_id);
                CREATE TABLE sections(
                    id INTEGER PRIMARY KEY,
                    name TEXT NOT NULL UNIQUE COLLATE NOCASE
                );
                CREATE TABLE channel_sections(
                    channel_id INTEGER PRIMARY KEY REFERENCES channels(id) ON DELETE CASCADE,
                    section_id INTEGER NOT NULL REFERENCES sections(id) ON DELETE CASCADE
                );
                CREATE INDEX channel_sections_section ON channel_sections(section_id);
                CREATE TABLE member_avatars(
                    member_id INTEGER PRIMARY KEY REFERENCES members(id) ON DELETE CASCADE,
                    digest TEXT NOT NULL,
                    rgba BLOB NOT NULL CHECK(length(rgba) = 4096)
                );
                CREATE TABLE member_profiles(
                    member_id INTEGER PRIMARY KEY REFERENCES members(id) ON DELETE CASCADE,
                    bio TEXT NOT NULL
                );
                CREATE TABLE channel_icons(
                    channel_id INTEGER PRIMARY KEY REFERENCES channels(id) ON DELETE CASCADE,
                    digest TEXT NOT NULL,
                    rgba BLOB NOT NULL CHECK(length(rgba) = 4096)
                );
                CREATE TABLE dm_channels(
                    channel_id INTEGER PRIMARY KEY REFERENCES channels(id) ON DELETE CASCADE,
                    member_a INTEGER NOT NULL REFERENCES members(id),
                    member_b INTEGER NOT NULL REFERENCES members(id),
                    UNIQUE(member_a, member_b)
                );
                CREATE INDEX dm_channels_a ON dm_channels(member_a);
                CREATE INDEX dm_channels_b ON dm_channels(member_b);
                CREATE TABLE server_emojis(
                    id INTEGER PRIMARY KEY,
                    name TEXT NOT NULL UNIQUE COLLATE NOCASE,
                    content_type TEXT NOT NULL,
                    digest TEXT NOT NULL,
                    data BLOB NOT NULL CHECK(length(data) <= 131072),
                    created_by INTEGER REFERENCES members(id),
                    created_at INTEGER NOT NULL
                );
                CREATE TABLE soundboard_clips(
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
                CREATE TABLE soundboard_chunks(
                    clip_id INTEGER NOT NULL REFERENCES soundboard_clips(id) ON DELETE CASCADE,
                    chunk_index INTEGER NOT NULL,
                    data BLOB NOT NULL,
                    PRIMARY KEY(clip_id, chunk_index)
                ) WITHOUT ROWID;

                CREATE TABLE history_config (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    max_file_bytes INTEGER NOT NULL,
                    max_total_bytes INTEGER NOT NULL,
                    retention_secs INTEGER,
                    upload_ttl_secs INTEGER NOT NULL,
                    warning_threshold_percent INTEGER NOT NULL,
                    policy_version INTEGER NOT NULL
                );
                INSERT INTO history_config VALUES (1, 67108864, 1073741824, NULL, 900, 80, 1);
                CREATE TABLE history_channel_state (
                    channel_id INTEGER PRIMARY KEY REFERENCES channels(id) ON DELETE CASCADE,
                    next_seq INTEGER NOT NULL DEFAULT 1,
                    next_change_seq INTEGER NOT NULL DEFAULT 1,
                    compacted_change_seq INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE history_messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
                    seq INTEGER NOT NULL,
                    author_id INTEGER REFERENCES members(id) ON DELETE SET NULL,
                    client_message_id TEXT NOT NULL,
                    payload_hash TEXT NOT NULL,
                    body TEXT NOT NULL,
                    body_bytes INTEGER NOT NULL,
                    created_at_ms INTEGER NOT NULL,
                    edited_at_ms INTEGER,
                    reply_to_seq INTEGER,
                    UNIQUE (channel_id, seq),
                    UNIQUE (channel_id, author_id, client_message_id)
                );
                CREATE INDEX idx_history_messages_channel_created ON history_messages (channel_id, created_at_ms);
                CREATE INDEX idx_history_messages_created ON history_messages (created_at_ms);
                CREATE TABLE history_receipts (
                    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
                    author_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
                    client_message_id TEXT NOT NULL,
                    message_id INTEGER NOT NULL,
                    message_seq INTEGER NOT NULL,
                    payload_hash TEXT NOT NULL,
                    deleted_reason TEXT CHECK (deleted_reason IS NULL OR deleted_reason IN ('deleted', 'expired')),
                    deleted_at_ms INTEGER,
                    PRIMARY KEY (channel_id, author_id, client_message_id)
                ) WITHOUT ROWID;
                CREATE INDEX idx_history_receipts_message ON history_receipts (channel_id, message_id);
                CREATE TABLE history_uploads (
                    id TEXT PRIMARY KEY,
                    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
                    member_id INTEGER REFERENCES members(id) ON DELETE SET NULL,
                    client_upload_id TEXT,
                    filename TEXT NOT NULL,
                    content_type TEXT NOT NULL,
                    size_bytes INTEGER NOT NULL,
                    received_bytes INTEGER NOT NULL DEFAULT 0,
                    expected_sha256 TEXT,
                    inline_image INTEGER NOT NULL DEFAULT 0,
                    width INTEGER,
                    height INTEGER,
                    state TEXT NOT NULL CHECK (state IN ('staging', 'committed')),
                    committed_message_id INTEGER REFERENCES history_messages(id) ON DELETE CASCADE,
                    created_at_ms INTEGER NOT NULL,
                    updated_at_ms INTEGER NOT NULL,
                    expires_at_ms INTEGER NOT NULL
                );
                CREATE UNIQUE INDEX idx_history_uploads_client_id
                    ON history_uploads (channel_id, member_id, client_upload_id)
                    WHERE client_upload_id IS NOT NULL AND state = 'staging';
                CREATE INDEX idx_history_uploads_staging_expires ON history_uploads (state, expires_at_ms);
                CREATE INDEX idx_history_uploads_staging_member ON history_uploads (state, member_id);
                CREATE TABLE history_chunks (
                    upload_id TEXT NOT NULL REFERENCES history_uploads(id) ON DELETE CASCADE,
                    chunk_index INTEGER NOT NULL,
                    byte_offset INTEGER NOT NULL,
                    byte_len INTEGER NOT NULL,
                    data BLOB NOT NULL,
                    PRIMARY KEY (upload_id, chunk_index),
                    UNIQUE (upload_id, byte_offset)
                );
                CREATE TABLE history_attachments (
                    id TEXT PRIMARY KEY,
                    message_id INTEGER NOT NULL REFERENCES history_messages(id) ON DELETE CASCADE,
                    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
                    position INTEGER NOT NULL,
                    upload_id TEXT NOT NULL UNIQUE REFERENCES history_uploads(id) ON DELETE CASCADE,
                    filename TEXT NOT NULL,
                    content_type TEXT NOT NULL,
                    size_bytes INTEGER NOT NULL,
                    sha256 TEXT NOT NULL,
                    inline_image INTEGER NOT NULL DEFAULT 0,
                    width INTEGER,
                    height INTEGER,
                    UNIQUE (message_id, position)
                );
                CREATE INDEX idx_history_attachments_channel_id ON history_attachments (channel_id, id);
                CREATE TABLE history_deletions (
                    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
                    change_seq INTEGER NOT NULL,
                    message_id INTEGER NOT NULL,
                    message_seq INTEGER NOT NULL,
                    reason TEXT NOT NULL CHECK (reason IN ('deleted', 'expired')),
                    deleted_at_ms INTEGER NOT NULL,
                    PRIMARY KEY (channel_id, change_seq)
                ) WITHOUT ROWID;
                CREATE TABLE history_usage (
                    id INTEGER PRIMARY KEY CHECK (id=1),
                    committed INTEGER NOT NULL CHECK (committed>=0),
                    reserved INTEGER NOT NULL CHECK (reserved>=0)
                );
                INSERT INTO history_usage(id, committed, reserved) VALUES (1, 0, 0);
                CREATE TRIGGER history_message_bytes_added AFTER INSERT ON history_messages
                BEGIN UPDATE history_usage SET committed=committed+NEW.body_bytes WHERE id=1; END;
                CREATE TRIGGER history_message_bytes_updated AFTER UPDATE OF body_bytes ON history_messages
                BEGIN UPDATE history_usage SET committed=committed+NEW.body_bytes-OLD.body_bytes WHERE id=1; END;
                CREATE TRIGGER history_message_bytes_removed AFTER DELETE ON history_messages
                BEGIN UPDATE history_usage SET committed=committed-OLD.body_bytes WHERE id=1; END;
                CREATE TABLE history_reactions (
                    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
                    message_id INTEGER NOT NULL REFERENCES history_messages(id) ON DELETE CASCADE,
                    member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
                    emoji TEXT NOT NULL,
                    PRIMARY KEY (message_id, member_id, emoji)
                ) WITHOUT ROWID;
                CREATE INDEX idx_history_reactions_message ON history_reactions (message_id);
                CREATE TRIGGER history_file_bytes_added AFTER INSERT ON history_attachments
                BEGIN UPDATE history_usage SET committed=committed+NEW.size_bytes WHERE id=1; END;
                CREATE TRIGGER history_file_bytes_removed AFTER DELETE ON history_attachments
                BEGIN UPDATE history_usage SET committed=committed-OLD.size_bytes WHERE id=1; END;
                CREATE TRIGGER history_reserve_added AFTER INSERT ON history_uploads WHEN NEW.state='staging'
                BEGIN UPDATE history_usage SET reserved=reserved+NEW.size_bytes WHERE id=1; END;
                CREATE TRIGGER history_reserve_removed AFTER DELETE ON history_uploads WHEN OLD.state='staging'
                BEGIN UPDATE history_usage SET reserved=reserved-OLD.size_bytes WHERE id=1; END;
                CREATE TRIGGER history_reserve_committed AFTER UPDATE OF state ON history_uploads
                WHEN OLD.state='staging' AND NEW.state='committed'
                BEGIN UPDATE history_usage SET reserved=reserved-OLD.size_bytes WHERE id=1; END;

                CREATE VIEW inaccessible_staged_uploads AS
                SELECT u.id, u.member_id, u.channel_id
                FROM history_uploads AS u
                JOIN channels AS c ON c.id = u.channel_id
                WHERE u.state = 'staging' AND (
                    NOT EXISTS (SELECT 1 FROM members AS m WHERE m.id = u.member_id AND m.removed_at IS NULL)
                    OR (c.private = 1 AND NOT EXISTS (
                        SELECT 1 FROM member_roles AS r
                        JOIN channel_grants AS g ON g.role_id = r.role_id
                        WHERE r.member_id = u.member_id AND g.channel_id = u.channel_id
                    ))
                );
                CREATE TRIGGER release_uploads_on_role_loss AFTER DELETE ON member_roles
                BEGIN DELETE FROM history_uploads WHERE id IN (SELECT id FROM inaccessible_staged_uploads WHERE member_id = OLD.member_id); END;
                CREATE TRIGGER release_uploads_on_grant_loss AFTER DELETE ON channel_grants
                BEGIN DELETE FROM history_uploads WHERE id IN (SELECT id FROM inaccessible_staged_uploads WHERE channel_id = OLD.channel_id); END;
                CREATE TRIGGER release_uploads_on_removal AFTER UPDATE OF removed_at ON members
                WHEN OLD.removed_at IS NULL AND NEW.removed_at IS NOT NULL
                BEGIN DELETE FROM history_uploads WHERE member_id = NEW.id AND state = 'staging'; END;",
            )?;

            // Populate realistic v1.4.4 state: members, sessions, presence,
            // private + DM channels, messages (edited, reply, spoiler),
            // committed attachment, DM staging upload, removed-member staging
            // upload, reaction, receipt and deletion tombstone.
            let joined_s = pre_ms / 1000;
            db.execute(
                "INSERT INTO members(id, display_name, rank, joined_at, removed_at) VALUES
                 (1, 'Owner', 'owner', ?1, NULL),
                 (2, 'Mara', 'member', ?1, NULL),
                 (3, 'Ghost', 'member', ?1, ?1)",
                [joined_s],
            )?;
            db.execute(
                "INSERT INTO member_avatars(member_id, digest, rgba) VALUES (1, ?1, ?2)",
                rusqlite::params![&legacy_digest, &legacy_rgba],
            )?;
            db.execute(
                "INSERT INTO sessions(token_hash, member_id, created_at) VALUES (?1, 1, ?3), (?2, 2, ?3)",
                rusqlite::params![session_hash(&owner_tok), session_hash(&member_tok), joined_s],
            )?;
            db.execute(
                "INSERT INTO workspace_presence(token_hash, client_id, seen_at, voice_channel)
                 VALUES (?1, 'legacy-tab', ?2, 2)",
                rusqlite::params![session_hash(&owner_tok), pre_ms],
            )?;
            db.execute_batch(
                "INSERT INTO channels(id, name, kind, private) VALUES
                 (3, 'vault', 'text', 1),
                 (4, 'dm-1-2', 'text', 1);
                 INSERT INTO roles(id, name) VALUES (1, 'crew');
                 INSERT INTO member_roles(role_id, member_id) VALUES (1, 1), (1, 2);
                 INSERT INTO channel_grants(role_id, channel_id) VALUES (1, 3);
                 INSERT INTO dm_channels(channel_id, member_a, member_b) VALUES (4, 1, 2);
                 INSERT INTO history_channel_state(channel_id, next_seq, next_change_seq, compacted_change_seq) VALUES
                 (1, 4, 2, 0), (3, 2, 1, 0), (4, 2, 1, 0);",
            )?;
            let body1 = "lantern ||hidden_spoiler|| visible";
            let body2 = "attached file note";
            let body3 = "private vault note";
            let body4 = "direct message hello";
            db.execute(
                "INSERT INTO history_messages(id, channel_id, seq, author_id, client_message_id, payload_hash, body, body_bytes, created_at_ms, edited_at_ms, reply_to_seq) VALUES
                 (1, 1, 1, 1, 'm1', 'h1', ?1, ?2, ?5, ?5, NULL),
                 (2, 1, 2, 2, 'm2', 'h2', ?3, ?4, ?5, NULL, 1),
                 (3, 3, 1, 1, 'm3', 'h3', ?6, ?7, ?5, NULL, NULL),
                 (4, 4, 1, 2, 'm4', 'h4', ?8, ?9, ?5, NULL, NULL)",
                rusqlite::params![
                    body1,
                    body1.len() as i64,
                    body2,
                    body2.len() as i64,
                    pre_ms,
                    body3,
                    body3.len() as i64,
                    body4,
                    body4.len() as i64,
                ],
            )?;
            db.execute(
                "INSERT INTO history_receipts(channel_id, author_id, client_message_id, message_id, message_seq, payload_hash)
                 VALUES (1, 1, 'm1', 1, 1, 'h1')",
                [],
            )?;
            db.execute(
                "INSERT INTO history_deletions(channel_id, change_seq, message_id, message_seq, reason, deleted_at_ms)
                 VALUES (1, 1, 99, 3, 'deleted', ?1)",
                [pre_ms],
            )?;
            db.execute(
                "INSERT INTO history_reactions(channel_id, message_id, member_id, emoji) VALUES (1, 1, 2, '🔥')",
                [],
            )?;
            // Committed attachment on message 2.
            db.execute(
                "INSERT INTO history_uploads(id, channel_id, member_id, client_upload_id, filename, content_type, size_bytes, received_bytes, expected_sha256, inline_image, state, committed_message_id, created_at_ms, updated_at_ms, expires_at_ms)
                 VALUES ('upl_committed_1', 1, 2, NULL, 'notes.txt', 'text/plain', ?1, ?1, ?2, 0, 'committed', 2, ?3, ?3, ?4)",
                rusqlite::params![attachment_bytes.len() as i64, &attachment_sha, pre_ms, now_ms + 900_000],
            )?;
            db.execute(
                "INSERT INTO history_chunks(upload_id, chunk_index, byte_offset, byte_len, data)
                 VALUES ('upl_committed_1', 0, 0, ?1, ?2)",
                rusqlite::params![attachment_bytes.len() as i64, &attachment_bytes],
            )?;
            db.execute(
                "INSERT INTO history_attachments(id, message_id, channel_id, position, upload_id, filename, content_type, size_bytes, sha256, inline_image)
                 VALUES ('att_committed_1', 2, 1, 0, 'upl_committed_1', 'notes.txt', 'text/plain', ?1, ?2, 0)",
                rusqlite::params![attachment_bytes.len() as i64, &attachment_sha],
            )?;
            // Live staging upload in DM channel 4 (must survive v2.0.0 view recreation).
            db.execute(
                "INSERT INTO history_uploads(id, channel_id, member_id, client_upload_id, filename, content_type, size_bytes, received_bytes, inline_image, state, created_at_ms, updated_at_ms, expires_at_ms)
                 VALUES ('upl_dm_stage', 4, 1, 'dm-up', 'draft.bin', 'application/octet-stream', ?1, ?1, 0, 'staging', ?2, ?2, ?3)",
                rusqlite::params![dm_stage_bytes.len() as i64, pre_ms, now_ms + 900_000],
            )?;
            // Stale staging upload from removed member 3 (must be reconciled on startup).
            db.execute(
                "INSERT INTO history_uploads(id, channel_id, member_id, client_upload_id, filename, content_type, size_bytes, received_bytes, inline_image, state, created_at_ms, updated_at_ms, expires_at_ms)
                 VALUES ('upl_removed_stage', 3, 3, 'ghost-up', 'ghost.bin', 'application/octet-stream', 123, 0, 0, 'staging', ?1, ?1, ?2)",
                rusqlite::params![pre_ms, now_ms + 900_000],
            )?;
            assert_eq!(product::schema_version(&db)?, 0);
        }

        #[derive(Debug, PartialEq, Eq)]
        struct V144Snap {
            version: u32,
            master: Vec<(String, String, Option<String>)>,
            counts: Vec<(String, i64)>,
        }
        let snapshot_v144 = || -> Result<V144Snap> {
            let raw = rusqlite::Connection::open(dir.join("noise.sqlite3"))?;
            let version = product::schema_version(&raw)?;
            let master: Vec<(String, String, Option<String>)> = raw
                .prepare("SELECT type, name, sql FROM sqlite_master ORDER BY type, name")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let mut counts = Vec::new();
            for (typ, name, _) in &master {
                if typ == "table" && !name.starts_with("sqlite_") {
                    let n: i64 = raw.query_row(&format!("SELECT count(*) FROM \"{name}\""), [], |r| r.get(0))?;
                    counts.push((name.clone(), n));
                }
            }
            Ok(V144Snap { version, master, counts })
        };
        let before = snapshot_v144()?;

        // Preflight (as `noise-server restore` runs) must refuse the v1.4.4 store cleanly.
        let scratch = temp.path().join("scratch");
        let preflight_err = product::preflight(&dir, &scratch)
            .expect_err("preflight must refuse a v1.4.4 store");
        assert!(
            format!("{preflight_err:#}").contains("schema version 0"),
            "{preflight_err:#}"
        );

        // Opening the store directly and starting the host must also refuse cleanly.
        let open_err = product::open_store(&dir, false)
            .expect_err("open_store must refuse a v1.4.4 store");
        assert!(
            format!("{open_err:#}").contains("pre-rc.5"),
            "{open_err:#}"
        );

        let prod_hooks = || {
            product::PresenceHooks::default()
                .with_voice_preview(true)
                .with_streaming(true)
        };
        let endpoint = transport::server("127.0.0.1:0".parse()?, identity::server_config(&dir)?)?;
        let start_err = product::serve_with_hooks(endpoint, &dir, None, prod_hooks())
            .await
            .expect_err("host startup must refuse a v1.4.4 store");
        assert!(
            format!("{start_err:#}").contains("pre-rc.5"),
            "{start_err:#}"
        );

        // None of the refused opens mutated the v1.4.4 database.
        assert_eq!(snapshot_v144()?, before, "refused v1.4.4 store must not be half-migrated");
        Ok(())
    })
    .await
}

/// A fresh rc.7 host creates a complete store (without legacy `channel_grants`,
/// with `everyone` + `Moderator` and rc.4/rc.5 migration markers), supports
/// full 2.0 operations including >128 KiB avatar uploads, and reopens after a
/// clean close with identical `sqlite_master` and identical content across all
/// persistent tables.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fresh_rc7_store_reopens_with_identical_content() -> Result<()> {
    bounded(async {
        use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
        use ring::digest::{SHA256, digest};
        use std::collections::BTreeMap;

        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("state");
        identity::initialize(&dir)?;
        let prod_hooks = || {
            product::PresenceHooks::default()
                .with_voice_preview(true)
                .with_streaming(true)
        };

        // Initialize + bootstrap a fresh rc.7 store, start the host, and exercise 2.0 features.
        let boot_invite = {
            let mut db = product::open_store(&dir, true)?;
            let boot = accounts::bootstrap(&mut db)?;
            boot["invite"].as_str().context("boot invite")?.to_owned()
        };
        let host = Host::start_with_hooks(&dir, None, prod_hooks()).await?;
        let client = Client::connect(&host).await?;
        let owner_tok = random_secret();
        let joined = ok(client
            .call(None, "account", join_command(&boot_invite, &owner_tok, "Owner"))
            .await?);
        assert_eq!(joined["rank"], "owner");
        let (member_tok, member_id) = new_member(&host, &client, &owner_tok, "Mara").await?;

        ok(client.call(Some(&owner_tok), "account", json!({"op": "set_server_profile", "name": "FreshRc7"})).await?);
        ok(client.call(Some(&owner_tok), "account", json!({"op": "set_channel_topic", "channel_id": 1, "topic": "Welcome"})).await?);
        let role_id = ok(client.call(Some(&owner_tok), "account", json!({"op": "create_role", "name": "Crew"})).await?)["role_id"]
            .as_i64()
            .context("role_id")?;
        ok(client.call(Some(&owner_tok), "account", json!({"op": "assign_role", "role_id": role_id, "member_id": member_id})).await?);
        let sec_id = ok(client.call(Some(&owner_tok), "account", json!({"op": "create_section", "name": "Ops"})).await?)["section_id"]
            .as_i64()
            .context("section_id")?;
        let priv_ch = ok(client
            .call(Some(&owner_tok), "account", json!({"op": "create_channel", "name": "vault", "kind": "text", "private": true, "section_id": sec_id}))
            .await?)["channel_id"]
            .as_i64()
            .context("priv_ch")?;
        ok(client
            .call(Some(&owner_tok), "account", json!({"op": "set_channel_overrides", "channel_id": priv_ch, "target_type": "role", "target_id": role_id, "allow": ["view_channels", "send_messages"], "deny": []}))
            .await?);

        // Messages, edit, reaction, pin, thread reply, committed attachment, health checkpoint.
        let m1 = ok(client
            .call(Some(&owner_tok), "history", json!({"op": "send_message", "channel_id": 1, "client_message_id": "m1", "body": "hello world"}))
            .await?);
        let m1_id = m1["message"]["message_id"].as_i64().context("m1 id")?;
        let m1_seq = m1["message"]["seq"].as_i64().context("m1 seq")?;
        ok(client.call(Some(&owner_tok), "history", json!({"op": "edit_message", "channel_id": 1, "message_id": m1_id, "body": "hello world (edited)"})).await?);
        ok(client.call(Some(&member_tok), "history", json!({"op": "toggle_reaction", "channel_id": 1, "message_id": m1_id, "emoji": "🔥"})).await?);
        ok(client.call(Some(&owner_tok), "history", json!({"op": "pin_message", "channel_id": 1, "message_id": m1_id, "pinned": true})).await?);
        ok(client.call(Some(&member_tok), "history", json!({"op": "send_message", "channel_id": 1, "client_message_id": "r1", "body": "thread reply", "thread_root_seq": m1_seq})).await?);

        let payload = b"fresh rc.7 attachment bytes";
        let sha: String = digest(&SHA256, payload).as_ref().iter().map(|b| format!("{b:02x}")).collect();
        let up_id = ok(client
            .call(Some(&member_tok), "history", json!({
                "op": "start_upload", "channel_id": 1, "filename": "note.txt",
                "content_type": "text/plain", "size_bytes": payload.len(),
                "sha256": sha, "client_upload_id": "up1"
            }))
            .await?)["upload_id"]
            .as_str()
            .context("upload_id")?
            .to_owned();
        ok(client
            .call(Some(&member_tok), "history", json!({"op": "upload_chunk", "channel_id": 1, "upload_id": up_id, "offset": 0, "data_b64": BASE64.encode(payload)}))
            .await?);
        ok(client
            .call(Some(&member_tok), "history", json!({"op": "send_message", "channel_id": 1, "client_message_id": "m2", "body": "with file", "upload_ids": [up_id]}))
            .await?);
        ok(client.call(Some(&owner_tok), "health", json!({"op": "save_checkpoint"})).await?);

        // Upload a >128 KiB (between 128 KiB and 256 KiB decoded) full-size 360x360 JPEG avatar
        // over the product wire and read it back.
        let big_avatar_jpeg = {
            let mut img = image::RgbaImage::new(360, 360);
            let mut state: u32 = 0x1234_5678;
            for p in img.pixels_mut() {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                *p = image::Rgba([
                    (state >> 24) as u8,
                    (state >> 16) as u8,
                    (state >> 8) as u8,
                    255,
                ]);
            }
            let mut out = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgb8(image::DynamicImage::ImageRgba8(img).to_rgb8())
                .write_to(&mut out, image::ImageFormat::Jpeg)
                .unwrap();
            let jpeg = out.into_inner();
            assert!(
                jpeg.len() > 130_000 && jpeg.len() <= accounts::AVATAR_IMAGE_MAX_BYTES,
                "expected >128 KiB JPEG to test large wire budget, got {} bytes",
                jpeg.len()
            );
            jpeg
        };
        let big_b64 = BASE64.encode(&big_avatar_jpeg);
        let updated_me = ok(client
            .call(
                Some(&member_tok),
                "account",
                json!({
                    "op": "set_profile",
                    "avatar_image": {"content_type": "image/jpeg", "data_b64": &big_b64},
                }),
            )
            .await?);
        assert_eq!(updated_me["avatar_image"], true);
        let big_hash = updated_me["avatar_hash"].as_str().context("big hash")?.to_owned();

        // Non-`set_profile` requests over 128 KiB are rejected with `request_too_large`.
        let oversized_envelope = json!({
            "session": &member_tok,
            "request": {
                "area": "history",
                "command": {
                    "op": "send_message",
                    "channel_id": 1,
                    "client_message_id": "too-big",
                    "body": "x".repeat(product::MAX_REQUEST + 1024),
                }
            }
        });
        assert!(
            client
                .call(
                    Some(&member_tok),
                    "history",
                    oversized_envelope["request"]["command"].clone(),
                )
                .await
                .is_err()
        );
        let (mut tx, mut rx) = client.conn.open_bi().await?;
        tx.write_all(&serde_json::to_vec(&oversized_envelope)?).await?;
        tx.finish()?;
        let server_reply: Value = serde_json::from_slice(&rx.read_to_end(product::MAX_REQUEST).await?)?;
        denied(&server_reply, "request_too_large");

        drop(client);
        host.stop().await?;

        // Snapshot all persistent tables, sqlite_master, user_version and integrity after clean close.
        type MasterRows = Vec<(String, String, Option<String>)>;
        let snapshot_all = || -> Result<(u32, MasterRows, BTreeMap<String, Vec<String>>)> {
            let db = rusqlite::Connection::open(dir.join("noise.sqlite3"))?;
            let version = product::schema_version(&db)?;
            let check: String = db.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
            ensure!(check == "ok", "integrity_check failed: {check}");
            let fk: i64 = db
                .prepare("PRAGMA foreign_key_check")?
                .query_map([], |_| Ok(1i64))?
                .count() as i64;
            ensure!(fk == 0, "foreign_key_check returned {fk} violations");
            let master: Vec<(String, String, Option<String>)> = db
                .prepare("SELECT type, name, sql FROM sqlite_master ORDER BY type, name")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let mut tables = BTreeMap::new();
            for (typ, name, sql) in &master {
                if typ != "table" || name.starts_with("sqlite_") {
                    continue;
                }
                if sql.as_deref().is_some_and(|s| s.to_uppercase().contains("VIRTUAL TABLE"))
                    || name.starts_with("history_search_")
                    || matches!(
                        name.as_str(),
                        "health_egress" | "workspace_presence" | "active_member_clients" | "voice_preview_counter"
                    )
                {
                    continue;
                }
                let mut stmt = db.prepare(&format!("SELECT * FROM \"{name}\""))?;
                let col_count = stmt.column_count();
                let mut rows: Vec<String> = stmt
                    .query_map([], |row| {
                        let mut parts = Vec::with_capacity(col_count);
                        for i in 0..col_count {
                            let val = row.get_ref(i)?;
                            let cell = match val {
                                rusqlite::types::ValueRef::Text(b) => {
                                    format!("Text({:?})", String::from_utf8_lossy(b))
                                }
                                other => format!("{other:?}"),
                            };
                            parts.push(cell);
                        }
                        Ok(parts.join("|"))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                rows.sort();
                tables.insert(name.clone(), rows);
            }
            Ok((version, master, tables))
        };

        let snap1 = snapshot_all()?;
        assert_eq!(snap1.0, product::DATA_SCHEMA_VERSION);
        assert!(
            !snap1.2.contains_key("channel_grants"),
            "fresh rc.7 store should not create legacy channel_grants"
        );
        assert_eq!(snap1.2["roles"].len(), 3, "everyone + Moderator + Crew");
        assert!(
            snap1.2["schema_migrations"].iter().any(|r| r.contains("rc4_roles_permissions"))
                && snap1.2["schema_migrations"].iter().any(|r| r.contains("rc4_default_create_perms")),
            "fresh rc.7 store records the same schema_migrations markers as rc.6: {:?}",
            snap1.2["schema_migrations"]
        );

        // Reopen cleanly with a second host instance, verify read-only access, and close again.
        let host2 = Host::start_with_hooks(&dir, None, prod_hooks()).await?;
        let client2 = Client::connect(&host2).await?;
        let pins = ok(client2.call(Some(&member_tok), "history", json!({"op": "list_pins", "channel_id": 1})).await?);
        assert_eq!(pins["pins"].as_array().map(Vec::len), Some(1));
        let who = ok(client2.call(Some(&member_tok), "account", json!({"op": "whoami"})).await?);
        assert_eq!(who["server"]["name"], "FreshRc7");
        assert_eq!(who["avatar_hash"], big_hash);
        assert_eq!(who["avatar_image"], true);
        let after_restart = ok(client2
            .call(Some(&owner_tok), "account", json!({"op": "get_member_avatar", "member_id": member_id}))
            .await?);
        assert_eq!(after_restart["image"]["data_b64"], big_b64);
        drop(client2);
        host2.stop().await?;

        let snap2 = snapshot_all()?;
        assert_eq!(snap2.0, snap1.0, "user_version must stay identical across reopen");
        assert_eq!(snap2.1, snap1.1, "sqlite_master must stay identical across reopen");
        let keys1: Vec<&String> = snap1.2.keys().collect();
        let keys2: Vec<&String> = snap2.2.keys().collect();
        assert_eq!(keys2, keys1, "table set must stay identical across reopen");
        for (table, rows1) in &snap1.2 {
            assert_eq!(
                &snap2.2[table], rows1,
                "table {table} changed on reopen"
            );
        }
        Ok(())
    })
    .await
}
