//! Owner health (UX work package 12): reachability results are tied to the
//! endpoint they tested (an HTTPS reading to the exact origin, one of the
//! server's own), and an invalid `NOISE_NATIVE_PUBLIC_ADDR` never
//! stops the host. Its own test binary: it changes the process environment
//! between host restarts.
use std::{path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use noise_relay::{accounts, health, identity, product, transport};
use quinn::{Connection, Endpoint};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};
use tokio::{task::JoinHandle, time::timeout};

/// Both tests change the process environment before starting a host: one at
/// a time.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const WAIT: Duration = Duration::from_secs(10);

struct Host {
    endpoint: Endpoint,
    addr: std::net::SocketAddr,
    task: JoinHandle<Result<()>>,
    conn: Connection,
    client: Endpoint,
}

impl Host {
    /// Start a host on `dir` with `NOISE_NATIVE_PUBLIC_ADDR` set to `public`.
    async fn start(dir: &Path, public: &str) -> Result<Self> {
        // SAFETY: this binary's only test sets it, before the host reads it.
        unsafe { std::env::set_var("NOISE_NATIVE_PUBLIC_ADDR", public) };
        let endpoint = transport::server("127.0.0.1:0".parse()?, identity::server_config(dir)?)?;
        let addr = endpoint.local_addr()?;
        let owned = dir.to_path_buf();
        let serving = endpoint.clone();
        let task = tokio::spawn(async move { product::serve(serving, &owned, None).await });
        let pin = identity::fingerprint(&dir.join("client"))?;
        let mode = transport::NativeTransport::configured()?;
        let client = mode.client(addr, identity::pinned_client_config_for(pin, mode)?)?;
        let conn = match timeout(WAIT, client.connect(addr, identity::SERVER_NAME)?).await {
            Ok(conn) => conn?,
            Err(_) if task.is_finished() => anyhow::bail!("the host did not start: {:?}", task.await?),
            Err(_) => anyhow::bail!("the host did not start"),
        };
        ensure!(product::request(&conn, b"PING").await? == b"PONG", "host not ready");
        Ok(Self { endpoint, addr, task, conn, client })
    }

    /// A further connection: the host answers one connection's requests in turn.
    async fn connect(&self) -> Result<Connection> {
        Ok(timeout(WAIT, self.client.connect(self.addr, identity::SERVER_NAME)?).await.context("connect")??)
    }

    async fn call(&self, session: &str, command: Value) -> Result<Value> {
        self.call_on(&self.conn, session, command).await
    }

    async fn call_on(&self, conn: &Connection, session: &str, command: Value) -> Result<Value> {
        let area = if command["op"] == "join" || command["op"] == "create_invite" { "account" } else { "health" };
        let session = (!session.is_empty()).then_some(session);
        let envelope = json!({"session": session, "request": {"area": area, "command": command}});
        let reply: Value = serde_json::from_slice(&product::request(conn, &serde_json::to_vec(&envelope)?).await?)?;
        ensure!(reply["ok"] == true, "expected success, got {reply}");
        Ok(reply["result"].clone())
    }

    async fn native_check(&self, owner: &str) -> Result<(Value, Value)> {
        self.check(owner, "native").await
    }

    async fn check(&self, owner: &str, id: &str) -> Result<(Value, Value)> {
        let o = self.call(owner, json!({"op": "overview"})).await?;
        let row = o["checks"].as_array().unwrap().iter().find(|c| c["id"] == id).cloned().context("check row")?;
        Ok((row, o))
    }

    async fn stop(self) -> Result<()> {
        self.conn.close(0u8.into(), b"done");
        self.client.close(0u8.into(), b"done");
        self.endpoint.close(0u8.into(), b"test host stopping");
        timeout(WAIT, self.task).await.context("host did not stop")???;
        timeout(WAIT, self.endpoint.wait_idle()).await.context("endpoint not idle")?;
        Ok(())
    }
}

fn secret() -> String {
    let mut bytes = [0u8; 32];
    SystemRandom::new().fill(&mut bytes).unwrap();
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Mara tests the native endpoint; returns the stored report.
async fn mara_tests(host: &Host, owner: &str, mara: &str, mara_id: i64) -> Result<Value> {
    let asked = host.call(owner, json!({"op": "request_reachability", "member_id": mara_id})).await?;
    let id = asked["request_id"].as_i64().unwrap();
    let accepted = host.call(mara, json!({"op": "accept_reachability", "request_id": id})).await?;
    let plan = health::probe::plan(&format!("https://127.0.0.1:{}", host.addr.port()), &accepted)?;
    let native = match &plan.native {
        Ok(_) => {
            health::probe::native(host.addr, plan.transport, plan.pin, &plan.token).await?;
            json!({"ok": true})
        }
        // What the app reports for a plan without a native endpoint.
        Err(why) => json!({"ok": false, "skipped": true, "detail": format!("not tested: {why}")}),
    };
    host.call(mara, json!({"op": "report_reachability", "request_id": id, "results": {"native": native}})).await
}

/// Mara's app reports `https` (its reading of an HTTPS origin).
async fn mara_reports(host: &Host, owner: &str, mara: &str, mara_id: i64, https: Value) -> Result<Value> {
    let asked = host.call(owner, json!({"op": "request_reachability", "member_id": mara_id})).await?;
    let id = asked["request_id"].as_i64().unwrap();
    host.call(mara, json!({"op": "accept_reachability", "request_id": id})).await?;
    host.call(mara, json!({"op": "report_reachability", "request_id": id, "results": {"https": https}})).await
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64
}

#[tokio::test]
async fn results_belong_to_their_endpoint_and_an_invalid_one_never_stops_the_host() -> Result<()> {
    let _serial = SERIAL.lock().await;
    timeout(Duration::from_secs(120), async {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("state");
        identity::initialize(&dir)?;
        let mut db = product::open_store(&dir, true)?;
        let invite = accounts::bootstrap(&mut db)?["invite"].as_str().context("invite")?.to_owned();
        drop(db);

        // Port 0: the host starts anyway; the native leg is untested, with
        // the reason, and stays out of the probe plan.
        let host = Host::start(&dir, "native-a.example:0").await?;
        let owner = secret();
        host.call("", json!({"op": "join", "invite": invite, "join_secret": owner, "display_name": "Jamie"})).await?;
        let created = host.call(&owner, json!({"op": "create_invite", "expires_at": now_ms() / 1000 + 3600, "max_uses": 1})).await?;
        let mara = secret();
        let joined = host
            .call("", json!({"op": "join", "invite": created["invite"], "join_secret": mara, "display_name": "Mara"}))
            .await?;
        let mara_id = joined["member_id"].as_i64().unwrap();
        let (native, _) = host.native_check(&owner).await?;
        assert_eq!((native["state"].as_str(), native["source"].as_str()), (Some("untested"), Some("config")), "{native}");
        assert_eq!(native["detail"], "untested: invalid NOISE_NATIVE_PUBLIC_ADDR (port 0)");
        let report = mara_tests(&host, &owner, &mara, mara_id).await?;
        assert_eq!(report["results"]["native"]["untested"], true, "{report}");
        let (native, _) = host.native_check(&owner).await?;
        assert_eq!(native["state"], "untested", "a report cannot pass an invalid endpoint");
        host.stop().await?;
        // Other invalid values: the host still starts.
        for bad in ["not an address", "native-a.example", "native-a.example:70000"] {
            let host = Host::start(&dir, bad).await?;
            let (native, _) = host.native_check(&owner).await?;
            assert!(native["detail"].as_str().unwrap().starts_with("untested: invalid NOISE_NATIVE_PUBLIC_ADDR ("), "{bad}: {native}");
            host.stop().await?;
        }

        // A pass on endpoint A, saved in the checkpoint.
        let host = Host::start(&dir, "native-a.example:47990").await?;
        let report = mara_tests(&host, &owner, &mara, mara_id).await?;
        assert_eq!(report["results"]["native"]["endpoint"], "native-a.example:47990/udp", "{report}");
        let (native, _) = host.native_check(&owner).await?;
        assert_eq!(native["state"], "ok", "{native}");
        host.call(&owner, json!({"op": "save_checkpoint"})).await?;
        host.stop().await?;

        // The endpoint changes: the old pass is not shown as a pass, and the
        // checkpoint flags it.
        let host = Host::start(&dir, "native-b.example:47991").await?;
        let (native, o) = host.native_check(&owner).await?;
        assert_eq!(native["state"], "untested", "{native}");
        assert_eq!(native["detail"], "not tested since the change · the last test was of native-a.example:47990/udp");
        assert_eq!(native["source"], "server");
        assert_eq!(native["tested_by"], Value::Null);
        assert!(o["checkpoint"]["worse"].as_array().unwrap().contains(&json!("native")), "{}", o["checkpoint"]);
        assert_ne!(o["summary"]["state"], "ok");
        // A new test of the new endpoint passes it.
        let report = mara_tests(&host, &owner, &mara, mara_id).await?;
        assert_eq!(report["results"]["native"]["endpoint"], "native-b.example:47991/udp");
        let (native, _) = host.native_check(&owner).await?;
        assert_eq!(native["state"], "ok");

        // A host name with several DNS answers: every eligible one is tried
        // within the budget. "localhost" may resolve to ::1 first; the host
        // listens on 127.0.0.1 only.
        let asked = host.call(&owner, json!({"op": "request_reachability", "member_id": mara_id})).await?;
        let id = asked["request_id"].as_i64().unwrap();
        let accepted = host.call(&mara, json!({"op": "accept_reachability", "request_id": id})).await?;
        let mut plan = health::probe::plan(&format!("https://localhost:{}", host.addr.port()), &accepted)?;
        plan.native = Ok(("localhost".into(), host.addr.port()));
        plan.https_origin = None;
        let answers: Vec<_> = tokio::net::lookup_host(("localhost", host.addr.port())).await?.collect();
        let report = health::probe::run(&plan, None).await;
        assert_eq!(report["native"]["ok"], true, "localhost is {answers:?}: {report}");
        // The app names the origin its HTTPS reading is of: the open one.
        plan.native = Err("not this time".into());
        plan.https_origin = Some("https://127.0.0.1:1".into());
        let report = health::probe::run(&plan, None).await;
        assert_eq!(report["https"]["origin"], "https://127.0.0.1:1", "{report}");
        host.call(&mara, json!({"op": "report_reachability", "request_id": id, "results": {}})).await?;
        host.stop().await?;

        // Two HTTPS origins: a reading counts only for the origin the app
        // tested, and only if it is one of this server's. Each origin keeps
        // its own result.
        // SAFETY: as above.
        let port = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        unsafe {
            std::env::set_var("NOISE_WEB_HTTP_ADDR", format!("127.0.0.1:{port}"));
            std::env::set_var("NOISE_WEB_ORIGINS", "https://a.example,https://b.example:8443");
        }
        let host = Host::start(&dir, "native-b.example:47991").await?;
        let until = now_ms() + 30 * 86_400_000;
        let (a, _) = host.check(&owner, "https:a.example:443").await?;
        let (b, _) = host.check(&owner, "https:b.example:8443").await?;
        assert_eq!((a["state"].as_str(), a["endpoint"].as_str()), (Some("untested"), Some("a.example:443")), "{a}");
        assert_eq!((b["state"].as_str(), b["endpoint"].as_str()), (Some("untested"), Some("b.example:8443")), "{b}");
        // Another origin, or none (an older app): counted for no origin.
        for leg in [json!({"ok": true, "origin": "https://evil.example"}), json!({"ok": true})] {
            let report = mara_reports(&host, &owner, &mara, mara_id, leg.clone()).await?;
            assert_eq!(report["results"]["https"]["untested"], true, "{leg}: {report}");
            assert_eq!(report["results"]["https"]["endpoint"], Value::Null);
            let (a, _) = host.check(&owner, "https:a.example:443").await?;
            let (b, _) = host.check(&owner, "https:b.example:8443").await?;
            assert_eq!((a["state"].as_str(), b["state"].as_str()), (Some("untested"), Some("untested")), "{leg}");
        }
        // A pass of the secondary origin is filed under it; the primary
        // stays untested.
        let report = mara_reports(&host, &owner, &mara, mara_id, json!({"ok": true, "origin": "https://b.example:8443", "cert_not_after_ms": until})).await?;
        assert_eq!(report["results"]["https"]["endpoint"], "b.example:8443", "{report}");
        assert_eq!(report["results"]["https"]["origin"], "https://b.example:8443");
        let (a, _) = host.check(&owner, "https:a.example:443").await?;
        let (b, _) = host.check(&owner, "https:b.example:8443").await?;
        assert_eq!(a["state"], "untested", "secondary pass must not mark primary healthy: {a}");
        assert_eq!((b["state"].as_str(), b["tested_by"].as_str()), (Some("ok"), Some("Mara")), "{b}");
        // A pass of the primary origin passes it while keeping the secondary's
        // stored result.
        let report = mara_reports(&host, &owner, &mara, mara_id, json!({"ok": true, "origin": "https://a.example", "cert_not_after_ms": until})).await?;
        assert_eq!(report["results"]["https"]["endpoint"], "a.example:443", "{report}");
        let (a, _) = host.check(&owner, "https:a.example:443").await?;
        let (b, _) = host.check(&owner, "https:b.example:8443").await?;
        assert_eq!((a["state"].as_str(), a["tested_by"].as_str()), (Some("ok"), Some("Mara")), "{a}");
        assert_eq!((b["state"].as_str(), b["tested_by"].as_str()), (Some("ok"), Some("Mara")), "{b}");
        // A failure on the secondary origin updates only the secondary row.
        mara_reports(&host, &owner, &mara, mara_id, json!({"ok": false, "origin": "https://b.example:8443", "detail": "TLS handshake failed"})).await?;
        let (a, _) = host.check(&owner, "https:a.example:443").await?;
        let (b, _) = host.check(&owner, "https:b.example:8443").await?;
        assert_eq!(a["state"], "ok", "{a}");
        assert_eq!((b["state"].as_str(), b["detail"].as_str()), (Some("failed"), Some("TLS handshake failed")), "{b}");
        // Save a checkpoint with origin A passing and origin B failing, then
        // reverse the configured origin order: IDs stay tied to each origin,
        // so reversing order must NOT flag a false downgrade.
        host.call(&owner, json!({"op": "save_checkpoint"})).await?;
        host.stop().await?;

        // SAFETY: as above.
        unsafe { std::env::set_var("NOISE_WEB_ORIGINS", "https://b.example:8443,https://a.example") };
        let host = Host::start(&dir, "native-b.example:47991").await?;
        let (a, o) = host.check(&owner, "https:a.example:443").await?;
        let (b, _) = host.check(&owner, "https:b.example:8443").await?;
        assert_eq!(a["state"], "ok", "{a}");
        assert_eq!(b["state"], "failed", "{b}");
        assert_eq!(
            o["checkpoint"]["worse"],
            json!([]),
            "reordering HTTPS origins must not trigger a false rollback prompt: {}",
            o["checkpoint"]
        );
        host.stop().await?;

        // Legacy checkpoint saved with the old positional "https" ID (A ok, B
        // failed): restarting with reversed origins treats the old "https" ID
        // as not comparable, never as a downgrade.
        {
            let db = product::open_store(&dir, false)?;
            let legacy = json!([
                {"id": "https", "label": "Public HTTPS", "detail": "reachable", "endpoint": "a.example:443", "state": "ok", "source": "outside", "tested_by": "Mara", "tested_at_ms": now_ms()},
                {"id": "https:b.example:8443", "label": "Public HTTPS", "detail": "TLS handshake failed", "endpoint": "b.example:8443", "state": "failed", "source": "outside", "tested_by": "Mara", "tested_at_ms": now_ms()}
            ]);
            db.execute("UPDATE health_checkpoint SET checks = ?1 WHERE id = 1", [legacy.to_string()])?;
        }
        let host = Host::start(&dir, "native-b.example:47991").await?;
        let o = host.call(&owner, json!({"op": "overview"})).await?;
        assert_eq!(
            o["checkpoint"]["worse"],
            json!([]),
            "legacy positional https ID must be treated as not comparable, not a downgrade: {}",
            o["checkpoint"]
        );
        host.stop().await?;

        // Reconfiguring to a new origin leaves the old result unused, and
        // replacing a passing origin in the checkpoint flags worse (both when
        // the replacement is untested and when it fails).
        // First restore a clean checkpoint with https:a.example:443 passing.
        // SAFETY: as above.
        unsafe { std::env::set_var("NOISE_WEB_ORIGINS", "https://a.example") };
        let host = Host::start(&dir, "native-b.example:47991").await?;
        let (a, _) = host.check(&owner, "https:a.example:443").await?;
        assert_eq!(a["state"], "ok", "{a}");
        host.call(&owner, json!({"op": "save_checkpoint"})).await?;
        host.stop().await?;

        // SAFETY: as above.
        unsafe { std::env::set_var("NOISE_WEB_ORIGINS", "https://c.example") };
        let host = Host::start(&dir, "native-b.example:47991").await?;
        let (c, o) = host.check(&owner, "https:c.example:443").await?;
        assert_eq!((c["state"].as_str(), c["endpoint"].as_str()), (Some("untested"), Some("c.example:443")), "{c}");
        assert_eq!(c["detail"], "not tested since the change · the last test was of b.example:8443");
        assert!(
            o["checkpoint"]["worse"].as_array().unwrap().contains(&json!("https:a.example:443")),
            "removed passing origin A must count as worse: {}",
            o["checkpoint"]
        );
        let saved_a = o["checkpoint"]["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "https:a.example:443")
            .expect("checkpoint.checks carries removed check metadata for the banner");
        assert_eq!((saved_a["label"].as_str(), saved_a["endpoint"].as_str()), (Some("Public HTTPS"), Some("a.example:443")));
        // Now the replacement origin C fails: BOTH C (new failing) and A (removed passing) are worse.
        mara_reports(&host, &owner, &mara, mara_id, json!({"ok": false, "origin": "https://c.example", "detail": "connection refused"})).await?;
        let (c, o) = host.check(&owner, "https:c.example:443").await?;
        assert_eq!(c["state"], "failed", "{c}");
        let worse = o["checkpoint"]["worse"].as_array().unwrap();
        assert!(worse.contains(&json!("https:c.example:443")), "new failing C must count as worse: {worse:?}");
        assert!(worse.contains(&json!("https:a.example:443")), "removed passing A must still count as worse: {worse:?}");
        host.stop().await?;

        // Post-upgrade recovery (findings 3 & 5): a 1.4.3 checkpoint while 1.4.4
        // runs must target 1.4.3 (image …:1.4.3 and noise-data-1.4.3.tgz), never
        // 1.4.4, and select `restart` (same schema) vs `restore` (changed or
        // unknown schema), all exposed on `overview` without `check_update`.
        // SAFETY: this binary's only test sets process env before Host::start.
        unsafe {
            std::env::set_var("NOISE_DEPLOYMENT", "compose:server:../host.env");
            std::env::set_var("NOISE_IMAGE_REF", "ghcr.io/jmpijll/noise:1.4.4");
        }
        // (a) Same schema (checkpoint 1.4.3 at schema 1, running 1.4.4 at schema 1):
        //     `recovery.kind == "restart"` with no restore step, targeting 1.4.3.
        {
            let db = product::open_store(&dir, false)?;
            db.execute(
                "UPDATE health_checkpoint SET version = '1.4.3', image_ref = 'ghcr.io/jmpijll/noise:1.4.3', schema_version = ?1 WHERE id = 1",
                [i64::from(product::DATA_SCHEMA_VERSION)],
            )?;
        }
        let host = Host::start(&dir, "native-b.example:47991").await?;
        let o = host.call(&owner, json!({"op": "overview"})).await?;
        assert_eq!(o["update"], Value::Null, "check_update was not called");
        assert!(
            o["checkpoint"]["worse"].as_array().unwrap().contains(&json!("https:a.example:443")),
            "checkpoint comparison is exposed on overview without check_update: {}",
            o["checkpoint"]
        );
        assert_eq!(o["schema_version"], product::DATA_SCHEMA_VERSION);
        assert_eq!(o["checkpoint"]["version"], "1.4.3");
        assert_eq!(o["checkpoint"]["schema_version"], product::DATA_SCHEMA_VERSION);
        assert_eq!(o["checkpoint"]["refreshable"], true, "older version checkpoint is refreshable: {}", o["checkpoint"]);
        assert!(o["checkpoint"]["stale_reason"].as_str().unwrap().contains("1.4.3"));
        assert_eq!(o["recovery"]["kind"], "restart", "same schema -> restart: {}", o["recovery"]);
        assert_eq!(o["recovery"]["copy_kind"], "conditional", "known schema -> conditional copy_kind: {}", o["recovery"]);
        let copy_text = o["recovery"]["copy_text"].as_str().unwrap();
        assert!(copy_text.contains(&format!("--if-schema-newer-than {}", product::DATA_SCHEMA_VERSION)), "{copy_text}");
        assert!(copy_text.contains("/backup/noise-data-1.4.3.tgz"), "{copy_text}");
        assert!(!o["recovery"]["copy_steps"].as_array().unwrap().is_empty());
        assert_eq!(o["recovery"]["target_version"], "1.4.3");
        assert_eq!(o["recovery"]["target_image"], "ghcr.io/jmpijll/noise:1.4.3");
        assert_eq!(o["recovery"]["backup_file"], "noise-data-1.4.3.tgz");
        let rec_text = o["steps"]["recovery"].as_str().unwrap();
        assert!(rec_text.contains("back to 1.4.3 (ghcr.io/jmpijll/noise:1.4.3)"), "{rec_text}");
        assert!(!rec_text.contains("back to 1.4.4"), "{rec_text}");
        assert!(!rec_text.contains("noise-data-1.4.4.tgz"), "{rec_text}");
        assert!(!rec_text.contains(" restore "), "restart flow has no restore step: {rec_text}");
        host.stop().await?;

        // (b) Changed schema (DB upgraded to schema N+1 after checkpoint at N):
        //     `recovery.kind == "restore"`, reason names both schemas, targets 1.4.3's backup.
        let upgraded_schema = product::DATA_SCHEMA_VERSION + 1;
        {
            let db = product::open_store(&dir, false)?;
            db.pragma_update(None, "user_version", upgraded_schema)?;
        }
        let host = Host::start(&dir, "native-b.example:47991").await?;
        let o = host.call(&owner, json!({"op": "overview"})).await?;
        assert_eq!(o["schema_version"], upgraded_schema);
        assert_eq!(o["recovery"]["kind"], "restore", "changed schema -> restore: {}", o["recovery"]);
        assert_eq!(o["recovery"]["copy_kind"], "conditional", "known checkpoint schema -> conditional copy_kind: {}", o["recovery"]);
        let reason = o["recovery"]["reason"].as_str().unwrap();
        assert!(
            reason.contains(&format!("schema {upgraded_schema}"))
                && reason.contains(&format!("schema {}", product::DATA_SCHEMA_VERSION)),
            "reason must name both schemas: {reason}"
        );
        assert_eq!(o["recovery"]["target_version"], "1.4.3");
        assert_eq!(o["recovery"]["backup_file"], "noise-data-1.4.3.tgz");
        let rec_text = o["steps"]["recovery"].as_str().unwrap();
        assert!(rec_text.contains("back to 1.4.3 (ghcr.io/jmpijll/noise:1.4.3)"), "{rec_text}");
        assert!(rec_text.contains("/backup/noise-data-1.4.3.tgz"), "{rec_text}");
        assert!(!rec_text.contains("back to 1.4.4") && !rec_text.contains("noise-data-1.4.4.tgz"), "{rec_text}");
        host.stop().await?;

        // (c) Old checkpoint without a schema version (schema_version IS NULL):
        //     defaults to `restore` for both live and copy flows, and is marked refreshable.
        {
            let db = product::open_store(&dir, false)?;
            db.pragma_update(None, "user_version", product::DATA_SCHEMA_VERSION)?;
            db.execute("UPDATE health_checkpoint SET schema_version = NULL WHERE id = 1", [])?;
        }
        let host = Host::start(&dir, "native-b.example:47991").await?;
        let o = host.call(&owner, json!({"op": "overview"})).await?;
        assert_eq!(o["checkpoint"]["schema_version"], Value::Null);
        assert_eq!(o["checkpoint"]["refreshable"], true);
        assert_eq!(o["recovery"]["kind"], "restore", "old checkpoint -> safe restore: {}", o["recovery"]);
        assert_eq!(o["recovery"]["copy_kind"], "restore", "old checkpoint -> unconditional copy restore: {}", o["recovery"]);
        assert_eq!(o["recovery"]["copy_text"], o["recovery"]["text"]);
        let reason = o["recovery"]["reason"].as_str().unwrap();
        assert!(reason.contains("no recorded schema version") && reason.contains("safe choice"), "{reason}");
        assert!(o["steps"]["recovery"].as_str().unwrap().contains("/backup/noise-data-1.4.3.tgz"));
        host.stop().await?;

        // (c2) Finding 3: Legacy checkpoint from the SAME running release with
        //      `schema_version IS NULL` must report `refreshable: true` and a
        //      `stale_reason`; calling `save_checkpoint` overwrites it cleanly,
        //      setting `schema_version`, `refreshable: false`, `recovery.kind: "restart"`,
        //      and `recovery.copy_kind: "conditional"`.
        {
            let db = product::open_store(&dir, false)?;
            db.execute(
                "UPDATE health_checkpoint SET version = ?1, schema_version = NULL WHERE id = 1",
                [env!("CARGO_PKG_VERSION")],
            )?;
        }
        let host = Host::start(&dir, "native-b.example:47991").await?;
        let o = host.call(&owner, json!({"op": "overview"})).await?;
        assert_eq!(o["checkpoint"]["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(o["checkpoint"]["schema_version"], Value::Null);
        assert_eq!(o["checkpoint"]["refreshable"], true, "same-release legacy checkpoint must be refreshable: {}", o["checkpoint"]);
        assert!(
            o["checkpoint"]["stale_reason"].as_str().unwrap().contains("without a data schema version"),
            "{}",
            o["checkpoint"]
        );
        assert_eq!(o["recovery"]["kind"], "restore");
        assert_eq!(o["recovery"]["copy_kind"], "restore");

        let saved = host.call(&owner, json!({"op": "save_checkpoint"})).await?;
        assert_eq!(saved["schema_version"], product::DATA_SCHEMA_VERSION);
        let o2 = host.call(&owner, json!({"op": "overview"})).await?;
        assert_eq!(o2["checkpoint"]["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(o2["checkpoint"]["schema_version"], product::DATA_SCHEMA_VERSION);
        assert_eq!(o2["checkpoint"]["refreshable"], false, "refreshed checkpoint is no longer refreshable: {}", o2["checkpoint"]);
        assert_eq!(o2["checkpoint"]["stale_reason"], Value::Null);
        assert_eq!(o2["recovery"]["kind"], "restart");
        assert_eq!(o2["recovery"]["copy_kind"], "conditional");
        assert!(
            o2["recovery"]["copy_text"]
                .as_str()
                .unwrap()
                .contains(&format!("--if-schema-newer-than {}", product::DATA_SCHEMA_VERSION)),
            "{}",
            o2["recovery"]
        );
        host.stop().await?;

        // (d) Pre-round-7 DB migration: `health_checkpoint` created without
        //     `schema_version` gains the column cleanly on `open_store` with NULL.
        {
            let legacy_tmp = tempfile::tempdir()?;
            let legacy_dir = legacy_tmp.path().join("legacy");
            identity::initialize(&legacy_dir)?;
            let raw = rusqlite::Connection::open(legacy_dir.join("noise.sqlite3"))?;
            raw.execute_batch(
                "CREATE TABLE health_checkpoint(
                    id INTEGER PRIMARY KEY CHECK(id = 1),
                    saved_at_ms INTEGER NOT NULL,
                    version TEXT NOT NULL,
                    image_ref TEXT,
                    checks TEXT NOT NULL
                 );
                 INSERT INTO health_checkpoint(id, saved_at_ms, version, image_ref, checks)
                 VALUES (1, 1000, '1.4.3', 'ghcr.io/jmpijll/noise:1.4.3', '[]');",
            )?;
            drop(raw);
            let migrated = product::open_store(&legacy_dir, true)?;
            let sv: Option<i64> = migrated.query_row(
                "SELECT schema_version FROM health_checkpoint WHERE id = 1",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(sv, None);
            assert_eq!(product::schema_version(&migrated)?, product::DATA_SCHEMA_VERSION);
        }
        Ok(())
    })
    .await
    .context("test exceeded its time limit")?
}

/// A release feed that answers every request after `delay`, counting them.
async fn slow_feed(delay: Duration) -> Result<(String, std::sync::Arc<std::sync::atomic::AtomicUsize>)> {
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/releases/latest", listener.local_addr()?);
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = hits.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            counted.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let _ = socket.read(&mut buf).await;
                tokio::time::sleep(delay).await;
                let _ = socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                    .await;
            });
        }
    });
    Ok((url, hits))
}

#[tokio::test]
async fn overview_does_not_block_on_slow_update_feed() -> Result<()> {
    use std::sync::atomic::Ordering;
    let _serial = SERIAL.lock().await;
    timeout(Duration::from_secs(120), async {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("state");
        identity::initialize(&dir)?;
        let mut db = product::open_store(&dir, true)?;
        let invite = accounts::bootstrap(&mut db)?["invite"].as_str().context("invite")?.to_owned();
        drop(db);

        let (feed, hits) = slow_feed(Duration::from_secs(1)).await?;
        // SAFETY: serialized by `SERIAL`; set before the host reads it.
        // The other test leaves an HTTPS origin behind, with which a host
        // refuses this unclaimed database that has no setup record.
        unsafe {
            std::env::remove_var("NOISE_WEB_HTTP_ADDR");
            std::env::remove_var("NOISE_WEB_ORIGINS");
            std::env::set_var("NOISE_UPDATE_FEED_URL", &feed);
        }
        let host = Host::start(&dir, "native-a.example:47990").await?;
        unsafe { std::env::remove_var("NOISE_UPDATE_FEED_URL") };
        let owner = secret();
        let joined = host
            .call("", json!({"op": "join", "invite": invite, "join_secret": owner, "display_name": "Jamie"}))
            .await?;
        let owner_id = joined["member_id"].as_i64().unwrap();

        // Two checks at once share one fetch; overview answers while both wait.
        let check = json!({"op": "check_update"});
        let (c1, c2, c3) = (host.connect().await?, host.connect().await?, host.connect().await?);
        let (first, second, overviews) = tokio::join!(
            host.call_on(&c1, &owner, check.clone()),
            host.call_on(&c2, &owner, check.clone()),
            async {
                tokio::time::sleep(Duration::from_millis(250)).await;
                let mut took = Vec::new();
                for _ in 0..3 {
                    let started = std::time::Instant::now();
                    let o = host.call_on(&c3, &owner, json!({"op": "overview"})).await?;
                    took.push((started.elapsed(), o["update"].clone()));
                }
                Ok::<_, anyhow::Error>(took)
            }
        );
        let (first, second) = (first?, second?);
        assert_eq!(first, second, "a waiting click reuses the fetched value");
        assert!(first["error"].is_string() || first["checked_at_ms"].is_i64(), "{first}");
        for (took, update) in overviews? {
            assert!(took < Duration::from_millis(400), "overview waited {took:?} on the feed");
            assert_eq!(update, Value::Null, "nothing cached while the first fetch is in flight");
        }
        assert_eq!(hits.load(Ordering::SeqCst), 1, "one fetch for two concurrent checks");
        let o = host.call(&owner, json!({"op": "overview"})).await?;
        assert_eq!(o["update"], first);
        host.stop().await?;

        // Reachability rows stay bounded, and a stored report prunes the
        // reported ones older than 90 days.
        let db = rusqlite::Connection::open(dir.join("noise.sqlite3"))?;
        let now = now_ms();
        for i in 0..100i64 {
            // Every eleventh row is 100 days old.
            let at = if i % 11 == 0 { now - 100 * 86_400_000 } else { now - 1000 * (100 - i) };
            db.execute(
                "INSERT INTO health_reach(member_id, requested_by, requested_at_ms, state, answered_at_ms, reported_at_ms, vantage, results)
                 VALUES (?1, ?1, ?2, 'reported', ?2, ?2, 'outside', '{}')",
                rusqlite::params![owner_id, at],
            )?;
        }
        drop(db);
        let host = Host::start(&dir, "native-a.example:47990").await?;
        let created = host.call(&owner, json!({"op": "create_invite", "expires_at": now_ms() / 1000 + 3600, "max_uses": 1})).await?;
        let mara = secret();
        let joined = host
            .call("", json!({"op": "join", "invite": created["invite"], "join_secret": mara, "display_name": "Mara"}))
            .await?;
        let mara_id = joined["member_id"].as_i64().unwrap();
        let o = host.call(&owner, json!({"op": "overview"})).await?;
        assert_eq!(o["reachability"]["last"]["by"], "Jamie", "{o}");
        host.call(&owner, json!({"op": "save_checkpoint"})).await?;
        mara_reports(&host, &owner, &mara, mara_id, json!({"ok": true, "origin": "https://noise.example"})).await?;
        host.stop().await?;
        let db = rusqlite::Connection::open(dir.join("noise.sqlite3"))?;
        let (total, old): (i64, i64) = db.query_row(
            "SELECT count(*), count(*) FILTER (WHERE state = 'reported' AND reported_at_ms < ?1) FROM health_reach",
            [now - 90 * 86_400_000],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert!(total <= 52, "health_reach stays bounded, has {total}");
        assert_eq!(old, 0, "reported rows over 90 days old are pruned");
        Ok(())
    })
    .await
    .context("test exceeded its time limit")?
}

#[test]
fn recent_reports_use_the_reported_index_without_sorting() -> Result<()> {
    let db = rusqlite::Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE members(id INTEGER PRIMARY KEY, display_name TEXT NOT NULL, removed_at INTEGER);",
    )?;
    health::schema(&db)?;
    let plan: Vec<String> = db
        .prepare(
            "EXPLAIN QUERY PLAN SELECT m.display_name, r.reported_at_ms, coalesce(r.vantage, 'unknown'), r.results
             FROM health_reach r JOIN members m ON m.id = r.member_id
             WHERE r.state = 'reported' ORDER BY r.reported_at_ms DESC, r.id DESC LIMIT 64",
        )?
        .query_map([], |r| r.get::<_, String>(3))?
        .collect::<rusqlite::Result<_>>()?;
    let plan = plan.join("\n");
    assert!(plan.contains("idx_health_reach_reported"), "{plan}");
    assert!(!plan.contains("TEMP B-TREE"), "{plan}");
    Ok(())
}
