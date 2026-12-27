//! Exercise the real CLI and the web API behind a simulated TLS proxy.
//! Never echo the host log, the claim, or a request body on test failure.
use std::{
    fs,
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use noise_relay::{identity, invite};
use serde_json::{Value, json};

const ORIGIN: &str = "https://noise.example:8443";
const WAIT: Duration = Duration::from_secs(10);

fn cli(op: &str, dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_noise-server"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("NOISE_") {
            cmd.env_remove(key);
        }
    }
    cmd.arg(op).arg(dir).stdin(Stdio::null());
    cmd
}

struct Host {
    child: Child,
    addr: SocketAddr,
    log: PathBuf,
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Host {
    fn spawn(dir: &Path, run: &str) -> Result<Self> {
        Self::spawn_with(dir, run, &[])
    }

    fn spawn_with(dir: &Path, run: &str, settings: &[(&str, &str)]) -> Result<Self> {
        let addr = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        let log = dir.with_file_name(run);
        let out = fs::File::create(&log)?;
        let child = cli("host", dir)
            .arg("127.0.0.1:0")
            .env("NOISE_WEB_HTTP_ADDR", addr.to_string())
            .env("NOISE_WEB_ORIGINS", ORIGIN)
            .envs(settings.iter().copied())
            .stdout(out.try_clone()?)
            .stderr(out)
            .spawn()?;
        Ok(Self { child, addr, log })
    }

    fn ready(&mut self) -> Result<bool> {
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            if self.child.try_wait()?.is_some() {
                return Ok(false);
            }
            if let Ok(health) = self.http("GET /health", "", "") {
                ensure!(health == r#"{"ok":true}"#, "unexpected public health data");
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        anyhow::bail!("host startup timed out")
    }

    fn http(&self, route: &str, headers: &str, body: &str) -> Result<String> {
        let mut stream = TcpStream::connect_timeout(&self.addr, Duration::from_millis(150))?;
        stream.set_read_timeout(Some(WAIT))?;
        write!(
            stream,
            "{route} HTTP/1.1\r\nHost: noise.example:8443\r\nConnection: close\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n{headers}\r\n{body}",
            body.len()
        )?;
        let mut data = String::new();
        stream.read_to_string(&mut data)?;
        Ok(data
            .split_once("\r\n\r\n")
            .context("HTTP reply")?
            .1
            .to_owned())
    }

    fn api(&self, pin: &str, body: Value) -> Result<Value> {
        let headers = format!("Origin: {ORIGIN}\r\nX-Noise-Server-Pin: {pin}\r\n");
        let reply = self.http("POST /api/v1/request", &headers, &body.to_string())?;
        Ok(serde_json::from_str(&reply)?)
    }

    fn log(&self) -> Result<String> {
        Ok(fs::read_to_string(&self.log)?)
    }
}

fn claim(output: &str, pin: &str) -> Result<String> {
    let prefix = format!("{ORIGIN}/client/#{pin}.");
    let token = output
        .lines()
        .find_map(|l| l.trim().strip_prefix(&prefix))
        .context("owner link")?;
    ensure!(
        token.len() == 43
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    );
    ensure!(output.matches(token).count() == 1 && output.matches("/client/#").count() == 1);
    ensure!(!output.contains("noise://") && !output.contains("\"invite\""));
    Ok(token.to_owned())
}

#[test]
fn first_start_rotates_until_the_web_client_claims_ownership() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("state");
    let mut first = Host::spawn(&dir, "first")?;
    ensure!(first.ready()?, "first start failed");
    let pin = invite::format_pin(&identity::fingerprint(&dir.join("client"))?);
    let old = claim(&first.log()?, &pin)?;
    ensure!(first.log()?.contains(
        "This is a new server. If you expected an existing one, stop and check the data folder."
    ));
    let status = cli("host-status", &dir).output()?;
    ensure!(status.status.success() && !String::from_utf8_lossy(&status.stdout).contains(&old));
    drop(first);

    let mut second = Host::spawn(&dir, "second")?;
    ensure!(second.ready()?);
    let current = claim(&second.log()?, &pin)?;
    ensure!(!second.log()?.contains("This is a new server."));
    ensure!(current != old);
    ensure!(second.http("GET /client/", "", "")?.contains("<html"));
    let join = |token: &str, secret: char| {
        second.api(&pin, json!({"request":{"area":"account","command":{
            "op":"join","invite":token,"join_secret":secret.to_string().repeat(43),"display_name":"Owner"
        }}}))
    };
    for invalid in [&old, &"x".repeat(43)] {
        ensure!(join(invalid, 'a')?["error"] == "invite_unavailable");
    }
    let preview = second.api(
        &pin,
        json!({"request":{"area":"account","command":{
            "op":"preview_invite","invite":current
        }}}),
    )?;
    ensure!(preview["result"]["grants_owner"] == true && preview["result"]["remaining_uses"] == 1);
    ensure!(join(&current, 'b')?["result"]["rank"] == "owner");
    ensure!(join(&current, 'c')?["error"] == "invite_unavailable");
    let health = second.api(
        &pin,
        json!({"session":"b".repeat(43),"request":{
            "area":"health","command":{"op":"overview"}
        }}),
    )?;
    ensure!(health["ok"] == true && !health.to_string().contains(&current));
    ensure!(second.log()?.matches(&current).count() == 1);
    drop(second);

    let mut third = Host::spawn(&dir, "third")?;
    ensure!(third.ready()? && !third.log()?.contains("/client/#"));
    let output = cli("bootstrap", &dir)
        .env("NOISE_WEB_ORIGINS", ORIGIN)
        .output()?;
    ensure!(!output.status.success() && output.stdout.is_empty());
    Ok(())
}

#[test]
fn two_concurrent_starts_publish_one_identity_and_one_claim() -> Result<()> {
    for precreated in [false, true] {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("state");
        if precreated {
            fs::create_dir(&dir)?;
        }
        let mut a = Host::spawn(&dir, "a")?;
        let mut b = Host::spawn(&dir, "b")?;
        ensure!(a.ready()? ^ b.ready()?, "expected one running host");
        let pin = invite::format_pin(&identity::fingerprint(&dir.join("client"))?);
        claim(&(a.log()? + &b.log()?), &pin)?;
        let db = rusqlite::Connection::open_with_flags(
            dir.join("noise.sqlite3"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let count: i64 = db.query_row(
            "SELECT count(*) FROM invites WHERE grants_owner=1",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(
            count, 1,
            "the losing start must not rotate the winning link"
        );
    }
    Ok(())
}

#[test]
fn a_partial_or_damaged_identity_is_never_replaced() -> Result<()> {
    for file in ["private.der", "client/server.der", "client/room.key"] {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("state");
        identity::initialize(&dir)?;
        ensure!(cli("bootstrap", &dir).output()?.status.success());
        let path = dir.join(file);
        fs::write(&path, b"damaged")?;
        let mut host = Host::spawn(&dir, "damaged")?;
        ensure!(!host.ready()? && !host.log()?.contains("/client/#"));
        ensure!(fs::read(&path)? == b"damaged");
        fs::remove_file(&path)?;
        let mut host = Host::spawn(&dir, "missing")?;
        ensure!(!host.ready()? && !path.exists() && !host.log()?.contains("/client/#"));
    }
    Ok(())
}

#[test]
fn losing_the_store_must_not_reopen_ownership() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("state");
    let mut host = Host::spawn(&dir, "first")?;
    ensure!(host.ready()?);
    drop(host);
    let path = dir.join("noise.sqlite3");
    fs::remove_file(&path)?;
    let mut host = Host::spawn(&dir, "lost")?;
    ensure!(!host.ready()? && !host.log()?.contains("/client/#") && !path.exists());
    ensure!(!cli("bootstrap", &dir).output()?.status.success() && !path.exists());
    fs::write(&path, [])?;
    let mut host = Host::spawn(&dir, "empty")?;
    ensure!(!host.ready()? && !host.log()?.contains("/client/#") && path.metadata()?.len() == 0);
    Ok(())
}

#[test]
fn bootstrap_uses_the_configured_https_origin_and_supports_json() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("state");
    ensure!(cli("init", &dir).output()?.status.success());
    let pin = invite::format_pin(&identity::fingerprint(&dir.join("client"))?);
    let text = cli("bootstrap", &dir)
        .env("NOISE_PUBLIC_ORIGIN", ORIGIN)
        .output()?;
    ensure!(text.status.success());
    let old = claim(std::str::from_utf8(&text.stdout)?, &pin)?;
    let out = cli("bootstrap", &dir)
        .env(
            "NOISE_WEB_ORIGINS",
            "http://localhost,https://NOISE.example:8443",
        )
        .args(["example.org:47990", "--json"])
        .output()?;
    ensure!(out.status.success());
    let result: Value = serde_json::from_slice(&out.stdout)?;
    let token = result["invite"].as_str().context("missing invite")?;
    ensure!(old != token && result["max_uses"] == 1);
    ensure!(result["web_url"] == format!("{ORIGIN}/client/#{pin}.{token}"));
    ensure!(
        result["url"]
            .as_str()
            .is_some_and(|url| url.starts_with("noise://example.org:47990/"))
    );
    Ok(())
}

#[test]
fn calls_warn_on_an_indirect_address_unless_explicitly_configured() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("state");
    for (n, origin) in [
        "https://127.0.0.1",
        "https://10.2.3.4",
        "https://104.16.0.1",
        "https://93.184.216.34",
        "https://10.2.3.4",
    ]
    .iter()
    .enumerate()
    {
        let listen = std::net::UdpSocket::bind("127.0.0.1:0")?
            .local_addr()?
            .to_string();
        let explicit = if n == 4 { "127.0.0.1:5000" } else { "" };
        let mut host = Host::spawn_with(
            &dir,
            &format!("warning-{n}"),
            &[
                ("NOISE_RTC_ADDR", &listen),
                ("NOISE_RTC_PUBLIC_ADDR", explicit),
                ("NOISE_RTC_PORT", "48991"),
                ("NOISE_WEB_ORIGINS", origin),
            ],
        )?;
        ensure!(host.ready()?);
        let log = host.log()?;
        let warning = "NOISE_RTC_PUBLIC_ADDR=<your public IPv4>:48991";
        ensure!(log.matches(warning).count() == usize::from(n < 3));
    }
    Ok(())
}

#[test]
fn untrusted_forwarding_keeps_one_shared_limit_and_gives_one_setting() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut host = Host::spawn(&tmp.path().join("state"), "log")?;
    ensure!(host.ready()?);
    // The first forwarded request can be a plain GET, before any sign-in.
    host.http("GET /health", "X-Real-IP: 192.0.2.1\r\n", "")?;
    let expected = "NOISE_WEB_TRUSTED_PROXIES=127.0.0.1/32";
    ensure!(host.log()?.contains(expected));
    let body = json!({"request":{"area":"account","command":{
        "op":"preview_invite","invite":"w".repeat(43)
    }}})
    .to_string();
    let mut limited = false;
    for i in 1..=16 {
        let headers = format!("X-Forwarded-For: 192.0.2.{i}\r\n");
        let reply = host.http("POST /api/v1/request", &headers, &body)?;
        let response: Value = serde_json::from_str(&reply)?;
        if response["error"] == "rate_limited" {
            ensure!(i > 10, "a group of ten should fit the preview burst");
            limited = true;
            break;
        }
        ensure!(response["result"]["status"] == "unknown");
    }
    ensure!(
        limited,
        "changing a forwarding header bypassed the shared limit"
    );
    let log = host.log()?;
    ensure!(log.matches(expected).count() == 1 && !log.contains("192.0.2."));
    Ok(())
}

#[test]
fn identity_alone_and_a_claimed_copy_without_wal_never_reopen_setup() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("live");
    let mut host = Host::spawn(&dir, "first")?;
    ensure!(host.ready()?);
    let pin = invite::format_pin(&identity::fingerprint(&dir.join("client"))?);
    let token = claim(&host.log()?, &pin)?;
    let db = rusqlite::Connection::open(dir.join("noise.sqlite3"))?;
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); BEGIN;")?;
    let members = |db: &rusqlite::Connection| -> Result<i64> {
        Ok(db.query_row("SELECT count(*) FROM members", [], |r| r.get(0))?)
    };
    ensure!(members(&db)? == 0);
    let reply = host.api(
        &pin,
        json!({"request":{"area":"account","command":{
            "op":"join","invite":token,"join_secret":"q".repeat(43),"display_name":"Owner"
        }}}),
    )?;
    ensure!(reply["result"]["rank"] == "owner");
    ensure!(!dir.join(".noise-unclaimed").exists());
    for (name, include_db) in [("keys", false), ("stale", true)] {
        let copy = tmp.path().join(name);
        fs::create_dir_all(copy.join("client"))?;
        for file in ["private.der", "client/server.der", "client/room.key"] {
            fs::copy(dir.join(file), copy.join(file))?;
        }
        let store = copy.join("noise.sqlite3");
        if include_db {
            fs::copy(dir.join("noise.sqlite3"), &store)?;
            ensure!(members(&rusqlite::Connection::open(&store)?)? == 0);
        }
        let mut attempt = Host::spawn(&copy, &format!("log-{name}"))?;
        ensure!(
            !attempt.ready()?,
            "a partial copy opened as an unclaimed server"
        );
        ensure!(!attempt.log()?.contains("/client/#"));
        ensure!(!cli("bootstrap", &copy).output()?.status.success());
        if !include_db {
            ensure!(noise_relay::product::open_store(&copy, true).is_err());
        }
        ensure!(store.exists() == include_db);
    }
    Ok(())
}

#[test]
fn mismatched_and_interrupted_owner_records_fail_closed() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("fresh");
    let other = tmp.path().join("other");
    noise_relay::product::setup::prepare(&dir)?;
    noise_relay::product::setup::prepare(&other)?;
    let marker = dir.join(".noise-unclaimed");
    let store = dir.join("noise.sqlite3");
    let own = fs::read(&marker)?;
    fs::copy(other.join(".noise-unclaimed"), &marker)?;
    ensure!(noise_relay::product::setup::prepare(&dir).is_err());
    fs::write(&marker, &own)?;
    fs::copy(other.join("noise.sqlite3"), &store)?;
    ensure!(noise_relay::product::setup::prepare(&dir).is_err());
    // A crash after retiring permission but before committing the owner
    // leaves a valid, empty database and an absent or truncated record.
    let marker = other.join(".noise-unclaimed");
    fs::write(&marker, [])?;
    ensure!(noise_relay::product::setup::prepare(&other).is_err());
    fs::remove_file(marker)?;
    ensure!(noise_relay::product::setup::prepare(&other).is_err());
    ensure!(!cli("bootstrap", &other).output()?.status.success());
    Ok(())
}

#[test]
fn interrupted_first_start_recovers_only_its_own_work() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("state");
    ensure!(cli("init", &dir).output()?.status.success());
    let pin = invite::format_pin(&identity::fingerprint(&dir.join("client"))?);
    fs::write(dir.join("host.lock"), [])?;
    let mut host = Host::spawn(&dir, "retry")?;
    ensure!(
        host.ready()?,
        "an interrupted first start left its own lock"
    );
    claim(&host.log()?, &pin)?;
    drop(host);

    let mount = tmp.path().join("mount");
    fs::create_dir_all(mount.join(".noise-writing/client"))?;
    fs::write(mount.join(".noise-writing/client/room.key"), b"partial")?;
    let mut retry = Host::spawn(&mount, "recovered")?;
    ensure!(retry.ready()?);
    let pin = invite::format_pin(&identity::fingerprint(&mount.join("client"))?);
    claim(&retry.log()?, &pin)?;

    let foreign = tmp.path().join("foreign");
    fs::create_dir_all(foreign.join(".noise-writing"))?;
    fs::write(foreign.join("unrelated"), b"leave this alone")?;
    let mut reject = Host::spawn(&foreign, "rejected")?;
    ensure!(!reject.ready()? && !foreign.join("private.der").exists());
    ensure!(fs::read(foreign.join("unrelated"))? == b"leave this alone");
    let incomplete = tmp.path().join("missing-proof");
    let staged = incomplete.join(".noise-installing");
    fs::create_dir(&incomplete)?;
    identity::initialize(&staged)?;
    fs::remove_file(staged.join(".noise-new"))?;
    let mut reject = Host::spawn(&incomplete, "missing-proof-log")?;
    ensure!(!reject.ready()? && !incomplete.join("client").exists());
    ensure!(staged.join("client/server.der").is_file() && staged.join("private.der").is_file());
    Ok(())
}

#[test]
fn detached_start_never_appends_a_claim_to_an_existing_read_handle() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("state");
    ensure!(cli("init", &dir).output()?.status.success());
    ensure!(cli("bootstrap", &dir).output()?.status.success());
    let log = dir.join("host.log");
    fs::write(&log, b"old log\n")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&log, fs::Permissions::from_mode(0o644))?;
    }
    let cycle = || -> Result<String> {
        let addr = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        let start = cli("host-start", &dir)
            .arg("127.0.0.1:0")
            .env("NOISE_WEB_HTTP_ADDR", addr.to_string())
            .env("NOISE_WEB_ORIGINS", ORIGIN)
            .output()?;
        let stop = cli("host-stop", &dir).output()?;
        ensure!(start.status.success() && stop.status.success());
        Ok(String::from_utf8(start.stderr)?)
    };
    let mut old = fs::File::open(&log)?;
    let warning = cycle()?;
    let mut before = String::new();
    old.read_to_string(&mut before)?;
    ensure!(
        !before.contains("/client/#"),
        "an old reader saw the new claim"
    );
    drop(old);
    // Windows may refuse atomic replacement while another process has
    // the old log open. In that case the only safe output is guidance.
    if cfg!(windows) && warning.contains("noise-server bootstrap") {
        ensure!(!warning.contains("/client/#") && fs::read(&log)? == b"old log\n");
        ensure!(!cycle()?.contains("noise-server bootstrap"));
    }
    let private = fs::read_to_string(&log)?;
    ensure!(private.starts_with("old log\n") && private.contains("/client/#"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(log.metadata()?.permissions().mode() & 0o777 == 0o600);
    }
    Ok(())
}

#[test]
fn legacy_unclaimed_database_requires_a_manual_link_and_never_rotates_it() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("legacy");
    identity::initialize(&dir)?;
    drop(noise_relay::product::open_store(&dir, true)?);
    ensure!(!dir.join(".noise-unclaimed").exists() && !dir.join(".noise-new").exists());
    let mut automatic = Host::spawn(&dir, "auto")?;
    ensure!(!automatic.ready()? && !automatic.log()?.contains("/client/#"));
    ensure!(automatic.log()?.contains("bootstrap"));
    let manual = cli("bootstrap", &dir)
        .env("NOISE_PUBLIC_ORIGIN", ORIGIN)
        .output()?;
    ensure!(manual.status.success());
    let pin = invite::format_pin(&identity::fingerprint(&dir.join("client"))?);
    let token = claim(std::str::from_utf8(&manual.stdout)?, &pin)?;
    let mut host = Host::spawn(&dir, "manual")?;
    ensure!(host.ready()? && !host.log()?.contains("/client/#"));
    let reply = host.api(
        &pin,
        json!({"request":{"area":"account","command":{
            "op":"join","invite":token,"join_secret":"j".repeat(43),"display_name":"Owner"
        }}}),
    )?;
    ensure!(reply["result"]["rank"] == "owner");
    Ok(())
}

#[test]
fn an_unusable_log_falls_back_to_private_manual_bootstrap() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("host");
    ensure!(cli("init", &dir).output()?.status.success());
    ensure!(cli("bootstrap", &dir).output()?.status.success());
    fs::create_dir(dir.join("host.log"))?;
    let addr = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let start = cli("host-start", &dir)
        .arg("127.0.0.1:0")
        .env("NOISE_WEB_HTTP_ADDR", addr.to_string())
        .env("NOISE_WEB_ORIGINS", ORIGIN)
        .output()?;
    let manual = cli("bootstrap", &dir)
        .env("NOISE_WEB_ORIGINS", ORIGIN)
        .output();
    let stop = cli("host-stop", &dir).output()?;
    ensure!(start.status.success() && stop.status.success());
    let warning = std::str::from_utf8(&start.stderr)?;
    ensure!(warning.contains("noise-server bootstrap") && !warning.contains("/client/#"));
    ensure!(!std::str::from_utf8(&start.stdout)?.contains("/client/#"));
    ensure!(fs::read_dir(dir.join("host.log"))?.next().is_none());
    let pin = invite::format_pin(&identity::fingerprint(&dir.join("client"))?);
    claim(std::str::from_utf8(&manual?.stdout)?, &pin)?;
    Ok(())
}

#[test]
fn resume_after_publishing_only_some_credentials_and_a_partial_staged_store() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("state");
    fs::create_dir(&dir)?;
    let staged = dir.join(".noise-installing");
    identity::initialize(&staged)?;
    fs::rename(staged.join("client"), dir.join("client"))?;
    let pin = invite::format_pin(&identity::fingerprint(&dir.join("client"))?);
    let mut host = Host::spawn(&dir, "partial-keys")?;
    ensure!(host.ready()?);
    claim(&host.log()?, &pin)?;
    drop(host);

    let dir = tmp.path().join("next");
    identity::initialize(&dir)?;
    fs::create_dir(dir.join(".noise-store"))?;
    fs::write(
        dir.join(".noise-store/noise.sqlite3"),
        b"interrupted creation",
    )?;
    let mut host = Host::spawn(&dir, "partial-store")?;
    ensure!(host.ready()? && !dir.join(".noise-store").exists());
    Ok(())
}
