//! Owner health API (`area: "health"`): the data behind Settings › Server ›
//! Overview & health, reachability requests to members' Windows apps, the
//! opt-in update check and the pre-update checkpoint. The pure parts live in
//! `crate::health`.
//!
//! Access: `overview`, `check_update`, `save_checkpoint` and
//! `request_reachability` are owner-only (`forbidden` for everyone else,
//! `unauthenticated` without a session). A member sees only reachability
//! requests addressed to them, and only learns who asked and when. `probe`
//! takes no session: it is the native leg of an accepted request and is
//! recognised by its 128-bit token alone, and only on the native endpoint.
use std::{
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Result, anyhow, ensure};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::{Product, ServerEvent};
use crate::{
    accounts::{self, Denied},
    health::{
        self, Check, ClientLeg, Deployment, EgressHistory, EgressMeter, ProbeTokens, StreamMetrics,
    },
};

/// Sampling period of the egress counter and the cgroup.
const SAMPLE: Duration = Duration::from_secs(10);
/// Save the current bucket at least this often (and at every rollover).
const SAVE_EVERY: u32 = 6;
/// How long a member has to answer a reachability request.
const REQUEST_TTL_MS: i64 = 10 * 60 * 1000;
/// How long after accepting a member may report.
const REPORT_TTL_MS: i64 = 3 * 60 * 1000;
/// An outside result older than this is stale.
const STALE_MS: i64 = 24 * 60 * 60 * 1000;
/// A repeated update check within this window answers from the last one.
const UPDATE_REUSE: Duration = Duration::from_secs(60);
/// A volume reading (directory size, write probe) is reused this long.
const VOLUME_REUSE: Duration = Duration::from_secs(2);
/// Reachability rows kept.
const KEEP_REQUESTS: i64 = 50;
/// Reported rows read for the overview and its checks.
const REPORT_LIMIT: i64 = 64;
/// Reported rows older than this are pruned when a new report is stored.
const REPORT_KEEP_MS: i64 = 90 * 24 * 60 * 60 * 1000;
/// The public native port the Windows app uses on the server's host name
/// when `NOISE_NATIVE_PUBLIC_ADDR` does not say otherwise.
pub(super) const NATIVE_PUBLIC_PORT: u16 = 47990;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Command {
    // Braced so `deny_unknown_fields` applies to them too.
    Overview {},
    CheckUpdate {},
    SaveCheckpoint {},
    RequestReachability { member_id: i64 },
    ReachabilityRequests {},
    AcceptReachability { request_id: i64 },
    DeclineReachability { request_id: i64 },
    ReportReachability { request_id: i64, results: ClientReport },
    Probe { token: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ClientReport {
    #[serde(default)]
    native: Option<ClientLeg>,
    #[serde(default)]
    webrtc: Option<ClientLeg>,
    #[serde(default)]
    https: Option<ClientLeg>,
}


struct Sample {
    history: EgressHistory,
    last_total: u64,
    last_at: Instant,
    current_kbps: Option<u64>,
    cgroup: Option<(Instant, health::CgroupSample)>,
    cpu_percent: Option<f64>,
}

pub(super) struct HealthState {
    pub(super) egress: &'static EgressMeter,
    pub(super) stream_metrics: &'static StreamMetrics,
    pub(super) probes: Arc<ProbeTokens>,
    /// Local port of the browser gateway's loopback leg to the relay.
    gateway_leg: Option<u16>,
    /// `NOISE_NATIVE_PUBLIC_ADDR`: the public native endpoint, host and
    /// port; `Err` (why) when it is set but invalid. An invalid diagnostic
    /// endpoint never stops the host: it is left out of the probe plan and
    /// the native check shows it as untested.
    native_public: std::result::Result<Option<(String, u16)>, String>,
    started_ms: i64,
    budget: Option<u32>,
    budget_source: Option<&'static str>,
    deployment: Deployment,
    image_ref: Option<String>,
    feed: String,
    origins: Vec<String>,
    gateway: std::sync::Weak<crate::rtc::Gateway>,
    sample: Mutex<Sample>,
    /// The last update check. Held only to read or store the value, never
    /// across the feed fetch, so `overview` never waits on the network.
    update: tokio::sync::Mutex<Option<(Instant, Value)>>,
    volume: Mutex<Option<(Instant, health::VolumeStat)>>,
    /// Single flight for `check_update`: concurrent clicks share one fetch.
    update_flight: tokio::sync::Mutex<()>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

impl HealthState {
    /// Read the documented deployment variables once, at start.
    pub(super) fn new(
        budget: Option<u32>,
        origins: Vec<String>,
        gateway: Option<&Arc<crate::rtc::Gateway>>,
        probes: Arc<ProbeTokens>,
        egress: &'static EgressMeter,
        stream_metrics: &'static StreamMetrics,
    ) -> Self {
        // Which variable the budget came from, for the tile's label only;
        // the figure is the one the host enforces (`budget`).
        let budget_source = budget.and(if env("NOISE_VIDEO_BUDGET_KBPS").is_some() {
            Some("payload")
        } else if env("NOISE_SERVER_UPLOAD_KBPS").is_some() {
            Some("uplink")
        } else {
            None
        });
        let native_public = match env("NOISE_NATIVE_PUBLIC_ADDR") {
            None => Ok(None),
            Some(value) => parse_public_addr(value.trim()).map(Some).map_err(|why| {
                let why = format!("invalid NOISE_NATIVE_PUBLIC_ADDR ({why})");
                eprintln!("Server health: {why}; the reachability test leaves the Windows app transport untested");
                why
            }),
        };
        Self {
            egress,
            stream_metrics,
            probes,
            gateway_leg: gateway.and_then(|g| g.upstream_port()),
            native_public,
            started_ms: now_ms(),
            budget,
            budget_source,
            deployment: {
                let mut deployment = health::parse_deployment(env("NOISE_DEPLOYMENT").as_deref());
                if env("NOISE_COMPOSE_PROXY").as_deref() == Some("1")
                    && let health::Deployment::Compose { service, env_file } = &deployment
                {
                    deployment = health::Deployment::ComposeProxy {
                        service: service.clone(),
                        env_file: env_file.clone(),
                    };
                }
                if let health::Deployment::Docker { volume, .. } = &mut deployment
                    && volume.is_none()
                {
                    *volume = health::parse_data_volume(env("NOISE_DATA_VOLUME").as_deref());
                }
                deployment
            },
            image_ref: health::parse_image_ref(env("NOISE_IMAGE_REF").as_deref()),
            feed: env("NOISE_UPDATE_FEED_URL").unwrap_or_else(|| health::DEFAULT_FEED.to_owned()),
            origins,
            gateway: gateway.map(Arc::downgrade).unwrap_or_default(),
            sample: Mutex::new(Sample {
                history: EgressHistory::new(),
                last_total: 0,
                last_at: Instant::now(),
                current_kbps: None,
                cgroup: None,
                cpu_percent: None,
            }),
            update: tokio::sync::Mutex::new(None),
            update_flight: tokio::sync::Mutex::new(()),
            volume: Mutex::new(None),
        }
    }

    fn webrtc_public(&self) -> Option<SocketAddr> {
        self.gateway.upgrade().map(|g| g.public_addr()).filter(|a| !a.ip().is_unspecified())
    }

    /// A relay connection from the browser gateway's own loopback endpoint:
    /// the gateway counts what it sends to browsers, so this leg is not.
    pub(super) fn is_gateway_leg(&self, remote: SocketAddr) -> bool {
        self.gateway_leg == Some(remote.port()) && remote.ip().to_canonical().is_loopback()
    }
}

/// Add the egress since the last sample to the history at `now`. Returns
/// whether the sample rolled over into a new bucket.
fn sample_egress(product: &Product, s: &mut Sample, now: i64, at: Instant) -> bool {
    let total = product.health.egress.total();
    let bytes = total.saturating_sub(s.last_total);
    let covered = at.duration_since(s.last_at).as_millis().max(1) as u64;
    s.last_total = total;
    s.last_at = at;
    s.current_kbps = Some(bytes.saturating_mul(8) / covered);
    s.history.record(now, bytes, covered).is_some()
}

/// Total wait for the final egress save during an orderly stop.
const SHUTDOWN_FLUSH_WAIT: Duration = Duration::from_millis(200);

/// Save `rows` and, once committed, mark them clean. A failed save (a busy
/// host, a full disk) leaves them dirty for the next attempt.
async fn save(product: &Product, rows: Vec<health::Bucket>, now: i64, shutdown: bool) -> bool {
    let saving = rows.clone();
    let work = move |db: &mut rusqlite::Connection| health::save_buckets(db, &saving, now);
    let saved = if shutdown {
        product
            .with_shutdown_write_db(SHUTDOWN_FLUSH_WAIT, work)
            .await
            .is_ok()
    } else {
        product
            .with_write_db_try(super::DB_BUSY_WAIT, work)
            .await
            .is_ok()
    };
    if saved {
        product.health.sample.lock().unwrap().history.mark_saved(&rows);
    }
    saved
}

/// Orderly shutdown: record the samples since the last tick and save every
/// dirty bucket, retrying a busy host a few times.
pub(super) async fn flush(product: &Product) {
    let now = now_ms();
    let rows = {
        let mut s = product.health.sample.lock().unwrap();
        sample_egress(product, &mut s, now, Instant::now());
        s.history.pending(now)
    };
    if rows.is_empty() {
        return;
    }
    // One bounded attempt: a busy database must never hold shutdown past its
    // budget (WP4: serve returns promptly, host.lock released). Losing the
    // last few minutes of egress samples on a busy stop is acceptable.
    if product.commit_gate.is_cancelled() || save(product, rows, now, true).await {
        return;
    }
    eprintln!("Server health: the last egress samples could not be saved");
}

/// Load persisted egress buckets before accepting client requests so an
/// immediate `overview` after restart already sees the saved 24 h history.
pub(super) async fn load_initial(product: &Product) {
    let started = now_ms();
    if let Ok(rows) = product
        .with_read_db(move |db| health::load_buckets(db, started))
        .await
    {
        product.health.sample.lock().unwrap().history.restore(rows, started);
    }
}

/// Samples the egress counter and the cgroup every 10 s, keeps the 24 h
/// history and saves its dirty buckets: at every rollover, once a minute,
/// and on the next tick after a failed save, so a finished bucket is kept
/// until it is stored. [`flush`] saves the rest on an orderly shutdown.
pub(super) async fn sampler(product: Arc<Product>) {
    let mut timer = tokio::time::interval_at(Instant::now() + SAMPLE, SAMPLE);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut ticks = 0u32;
    loop {
        tokio::select! {
            biased;
            () = product.requests.wait_stopping() => break,
            _ = timer.tick() => {}
        }
        if product.requests.is_stopping() {
            break;
        }
        let cgroup = tokio::task::spawn_blocking(health::current_cgroup)
            .await
            .ok()
            .flatten();
        if product.requests.is_stopping() {
            break;
        }
        let now = now_ms();
        let rows = {
            let mut s = product.health.sample.lock().unwrap();
            let at = Instant::now();
            let rolled = sample_egress(&product, &mut s, now, at);
            s.cpu_percent = match (&s.cgroup, &cgroup) {
                (Some((then, before)), Some(after)) => health::cpu_percent(
                    before,
                    after,
                    at.duration_since(*then),
                    std::thread::available_parallelism().map_or(1.0, |n| n.get() as f64),
                ),
                _ => None,
            };
            s.cgroup = cgroup.map(|c| (at, c));
            ticks += 1;
            (rolled || ticks.is_multiple_of(SAVE_EVERY) || s.history.behind(now))
                .then(|| s.history.pending(now))
                .filter(|rows| !rows.is_empty())
        };
        if let Some(rows) = rows {
            save(&product, rows, now, false).await;
        }
    }
}

/// `host:port` or `[v6]:port`, as in an invite address; the port is not 0.
/// The error is a short reason for the page.
fn parse_public_addr(value: &str) -> std::result::Result<(String, u16), String> {
    let port = value.rsplit_once(':').map(|(_, p)| p);
    if port.is_some_and(|p| p.parse::<u16>() == Ok(0)) {
        return Err("port 0".into());
    }
    if !crate::invite::valid_address(value) {
        return Err("expected the public host and port members use, such as noise.example.com:47990".into());
    }
    if let Ok(addr) = value.parse::<SocketAddr>() {
        return Ok((addr.ip().to_string(), addr.port()));
    }
    let (host, port) = value.rsplit_once(':').ok_or("no port")?;
    Ok((host.to_owned(), port.parse().map_err(|_| "invalid port")?))
}

/// The public endpoints a reachability test probes, as stored with each
/// result: a result counts only while its endpoint is still the current one.
struct Endpoints {
    webrtc: Option<String>,
    /// `None` when `NOISE_NATIVE_PUBLIC_ADDR` is invalid (not tested).
    native: Option<String>,
}

fn native_transport_name(product: &Product) -> &'static str {
    match product.listeners.native_transport {
        crate::transport::NativeTransport::Udp => "udp",
        crate::transport::NativeTransport::Tcp => "tcp",
    }
}

/// The browser origin's `host:port`: the first HTTPS one, else the first.
fn public_origin(product: &Product) -> Option<(String, u16)> {
    let origins = &product.health.origins;
    let public = origins.iter().find(|o| o.starts_with("https://")).or(origins.first())?;
    let url = url::Url::parse(public).ok()?;
    Some((url.host_str()?.to_owned(), url.port_or_known_default().unwrap_or(443)))
}

/// An HTTPS origin as `(https://host[:port], host:port)`.
fn https_origin(origin: &str) -> Option<(String, String)> {
    let url = url::Url::parse(origin)
        .ok()
        .filter(|u| u.scheme() == "https" && u.username().is_empty() && u.password().is_none())?;
    let endpoint = format!("{}:{}", url.host_str()?, url.port_or_known_default()?);
    Some((url.origin().ascii_serialization(), endpoint))
}

/// Configured HTTPS origins, canonicalised and deduplicated in order.
fn configured_https_origins(origins: &[String]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for raw in origins {
        if let Some(pair) = https_origin(raw)
            && !out.iter().any(|(o, _)| o == &pair.0)
        {
            out.push(pair);
        }
    }
    out
}

/// The app's HTTPS reading, filed under the exact origin it tested. A
/// reading of an origin that is not one of this server's HTTPS origins (or
/// that does not say which) is no result for any of them.
fn https_leg(origins: &[String], c: ClientLeg) -> Value {
    let tested = c.origin.as_deref().and_then(https_origin);
    let ours = tested.filter(|(origin, _)| {
        origins.iter().filter_map(|o| https_origin(o)).any(|(o, _)| &o == origin)
    });
    let Some((origin, endpoint)) = ours else {
        let what = c.origin.map_or_else(|| "an unnamed origin".to_owned(), |o| health::clean_detail(Some(o)).unwrap_or_default());
        return json!({"ok": false, "untested": true, "endpoint": null,
            "detail": format!("not counted: the app tested {what}, not one of this server's HTTPS origins")});
    };
    let mut leg = if c.skipped {
        json!({"ok": false, "untested": true, "detail": health::clean_detail(c.detail)})
    } else {
        json!({
            "ok": c.ok,
            "detail": health::clean_detail(c.detail),
            "cert_not_after_ms": c.cert_not_after_ms.filter(|_| c.ok),
        })
    };
    leg["origin"] = origin.into();
    leg["endpoint"] = endpoint.into();
    leg
}

fn endpoints(product: &Product) -> Endpoints {
    let origin = public_origin(product);
    let transport = native_transport_name(product);
    Endpoints {
        webrtc: product.health.webrtc_public().map(|a| format!("{a}/udp")),
        native: match &product.health.native_public {
            Err(_) => None,
            Ok(Some((host, port))) => Some(format!("{host}:{port}/{transport}")),
            Ok(None) => Some(format!(
                "{}:{NATIVE_PUBLIC_PORT}/{transport}",
                origin.as_ref().map_or("?", |(host, _)| host.as_str())
            )),
        },
    }
}

/// The native endpoint members' apps connect to, as presence advertises it
/// (`native_port`, and `native_host` when configured): the configured
/// `NOISE_NATIVE_PUBLIC_ADDR`, else this listener's own port on the server's
/// host name.
pub(super) fn member_native_endpoint(product: &Product) -> (Option<&str>, u16) {
    match &product.health.native_public {
        Ok(Some((host, port))) => (Some(host.as_str()), *port),
        _ => (None, product.listeners.native.port()),
    }
}

fn session_of(session: Option<String>) -> Result<String> {
    session.ok_or_else(|| Denied::Unauthenticated.into())
}

pub(super) async fn request(
    product: &Arc<Product>,
    session: Option<String>,
    command: Command,
    native_from: Option<IpAddr>,
) -> Result<Value> {
    match command {
        Command::Probe { token } => {
            // Only on the native endpoint: there the source address is the
            // member's own, not a reverse proxy's.
            let ip = native_from.ok_or(Denied::Forbidden)?;
            let token = health::unhex16(&token).ok_or(Denied::InvalidInput("token"))?;
            product
                .health
                .probes
                .native(&token, ip)
                .ok_or(Denied::NotFound)?;
            Ok(json!({"probed": true}))
        }
        Command::Overview {} => overview(product, session_of(session)?).await,
        Command::CheckUpdate {} => check_update(product, session_of(session)?).await,
        Command::SaveCheckpoint {} => save_checkpoint(product, session_of(session)?).await,
        Command::RequestReachability { member_id } => {
            let session = session_of(session)?;
            let now = now_ms();
            let id = product
                .with_write_db(move |db| {
                    let tx = db.transaction()?;
                    let actor = owner(&tx, &session)?;
                    let target: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM members WHERE id = ?1 AND removed_at IS NULL)",
                        [member_id],
                        |r| r.get(0),
                    )?;
                    ensure!(target, Denied::NotFound);
                    expire(&tx, now)?;
                    let open: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM health_reach WHERE member_id = ?1 AND state IN ('pending','accepted'))",
                        [member_id],
                        |r| r.get(0),
                    )?;
                    ensure!(!open, Denied::Conflict("pending"));
                    tx.execute(
                        "INSERT INTO health_reach(member_id, requested_by, requested_at_ms, state) VALUES (?1, ?2, ?3, 'pending')",
                        params![member_id, actor, now],
                    )?;
                    let id = tx.last_insert_rowid();
                    tx.execute(
                        "DELETE FROM health_reach WHERE id <= (SELECT max(id) FROM health_reach) - ?1",
                        [KEEP_REQUESTS],
                    )?;
                    tx.commit()?;
                    Ok(id)
                })
                .await?;
            product.emit(ServerEvent::Reachability { member_id });
            product.emit(ServerEvent::Health);
            Ok(json!({"request_id": id, "expires_at_ms": now + REQUEST_TTL_MS}))
        }
        Command::ReachabilityRequests {} => {
            let session = session_of(session)?;
            let now = now_ms();
            product
                .with_read_db(move |db| {
                    let member = accounts::authenticate(db, &session)?;
                    let mut stmt = db.prepare(
                        "SELECT r.id, r.requested_at_ms, m.display_name FROM health_reach r
                         JOIN members m ON m.id = r.requested_by
                         WHERE r.member_id = ?1 AND r.state = 'pending' AND r.requested_at_ms > ?2
                         ORDER BY r.id",
                    )?;
                    let requests = stmt
                        .query_map(params![member, now - REQUEST_TTL_MS], |r| {
                            let at: i64 = r.get(1)?;
                            Ok(json!({"request_id": r.get::<_, i64>(0)?, "requested_at_ms": at,
                                "expires_at_ms": at + REQUEST_TTL_MS, "requested_by": r.get::<_, String>(2)?}))
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    Ok(json!({"requests": requests}))
                })
                .await
        }
        Command::AcceptReachability { request_id } => {
            let session = session_of(session)?;
            let now = now_ms();
            answer(product, session, request_id, now, true).await?;
            let webrtc = product.health.webrtc_public();
            let token = product.health.probes.issue_for_endpoint(request_id, webrtc)?;
            product.emit(ServerEvent::Health);
            let listeners = &product.listeners;
            Ok(json!({
                "request_id": request_id,
                "token": health::hex(&token),
                "pin": product.server_pin,
                // The public native endpoint members use: the configured
                // one, else the Windows app's own (the server's host name
                // on port 47990). Never the listener's own port, which a
                // container or router may map.
                "native": match &product.health.native_public {
                    // Nothing valid to test: the app reports it untested.
                    Err(why) => json!({"untested": why, "transport": listeners.native_transport}),
                    Ok(public) => json!({
                        "host": public.as_ref().map(|(host, _)| host),
                        "port": public.as_ref().map_or(NATIVE_PUBLIC_PORT, |(_, p)| *p),
                        "transport": listeners.native_transport,
                    }),
                },
                "webrtc": webrtc.map(|a| a.to_string()),
                "expires_at_ms": now + REPORT_TTL_MS,
            }))
        }
        Command::DeclineReachability { request_id } => {
            let session = session_of(session)?;
            answer(product, session, request_id, now_ms(), false).await?;
            product.emit(ServerEvent::Health);
            Ok(json!({"declined": true}))
        }
        Command::ReportReachability {
            request_id,
            results,
        } => {
            let session = session_of(session)?;
            let now = now_ms();
            // The host's observations are read, not consumed: the token
            // lives until the report is committed, so a failed save can be
            // retried with the same observations.
            let (seen, tested_webrtc) = product.health.probes.peek_with_endpoint(request_id);
            // Each result keeps the endpoint it tested: it counts only while
            // that is still the current one.
            let ep = endpoints(product);
            let on = |mut leg: Value, endpoint: &Option<String>| {
                leg["endpoint"] = endpoint.clone().into();
                leg
            };
            let stored = json!({
                "native": on(health::leg(results.native, seen.native), &ep.native),
                "webrtc": tested_webrtc.map(|a| on(health::leg(results.webrtc, seen.webrtc), &Some(format!("{a}/udp")))),
                // The HTTPS origin usually ends at a proxy the host cannot
                // see behind: this leg is the app's own reading, of the
                // origin it names.
                "https": results.https.map(|c| https_leg(&product.health.origins, c)),
            });
            // Per transport above; the row's summary is the native leg's,
            // else the WebRTC leg's.
            let vantage = seen.vantage();
            let text = stored.to_string();
            product
                .with_write_db(move |db| {
                    let tx = db.transaction()?;
                    let member = accounts::authenticate(&tx, &session)?;
                    accepted_request(&tx, member, request_id, now)?;
                    tx.execute(
                        "UPDATE health_reach SET state = 'reported', reported_at_ms = ?1, vantage = ?2, results = ?3 WHERE id = ?4",
                        params![now, vantage, text, request_id],
                    )?;
                    tx.execute(
                        "DELETE FROM health_reach WHERE state = 'reported' AND reported_at_ms < ?1",
                        [now - REPORT_KEEP_MS],
                    )?;
                    tx.commit()?;
                    Ok(())
                })
                .await?;
            product.health.probes.remove(request_id);
            product.emit(ServerEvent::Health);
            Ok(json!({"request_id": request_id, "vantage": vantage, "results": stored}))
        }
    }
}

fn owner(db: &rusqlite::Connection, session: &str) -> Result<i64> {
    let member = accounts::authenticate(db, session)?;
    ensure!(health::is_owner(db, member)?, Denied::Forbidden);
    Ok(member)
}

fn expire(db: &rusqlite::Connection, now: i64) -> Result<()> {
    db.execute(
        "UPDATE health_reach SET state = 'expired'
         WHERE (state = 'pending' AND requested_at_ms <= ?1) OR (state = 'accepted' AND answered_at_ms <= ?2)",
        params![now - REQUEST_TTL_MS, now - REPORT_TTL_MS],
    )?;
    Ok(())
}

fn accepted_request(db: &rusqlite::Connection, member: i64, id: i64, now: i64) -> Result<()> {
    let ok: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM health_reach WHERE id = ?1 AND member_id = ?2 AND state = 'accepted' AND answered_at_ms > ?3)",
        params![id, member, now - REPORT_TTL_MS],
        |r| r.get(0),
    )?;
    ensure!(ok, Denied::NotFound);
    Ok(())
}

async fn answer(product: &Product, session: String, id: i64, now: i64, accept: bool) -> Result<()> {
    product
        .with_write_db(move |db| {
            let tx = db.transaction()?;
            let member = accounts::authenticate(&tx, &session)?;
            expire(&tx, now)?;
            let changed = tx.execute(
                "UPDATE health_reach SET state = ?1, answered_at_ms = ?2
                 WHERE id = ?3 AND member_id = ?4 AND state = 'pending'",
                params![if accept { "accepted" } else { "declined" }, now, id, member],
            )?;
            // Someone else's request, an answered or expired one: all the
            // same to the caller, so the reply reveals nothing.
            ensure!(changed == 1, Denied::NotFound);
            tx.commit()?;
            Ok(())
        })
        .await
}

/// What the database contributes to the overview, read in one go.
struct Stored {
    members: i64,
    online: i64,
    in_voice: i64,
    /// Reported reachability runs, newest first (bounded by `KEEP_REQUESTS`),
    /// so each configured HTTPS origin keeps its own latest reading.
    reports: Vec<Report>,
    requests: Vec<Value>,
    schema_version: u32,
    checkpoint: Option<SavedCheckpoint>,
    storage: crate::history::Policy,
}

struct SavedCheckpoint {
    saved_at_ms: i64,
    version: String,
    image_ref: Option<String>,
    schema_version: Option<u32>,
    checks: Vec<Check>,
}

struct Report {
    by: String,
    at: i64,
    vantage: String,
    results: Value,
}

/// Reported reachability runs, newest first, at most [`REPORT_LIMIT`]; read
/// through `idx_health_reach_reported`, so the order needs no sort.
fn recent_reports(db: &rusqlite::Connection) -> Result<Vec<Report>> {
    let mut stmt = db.prepare_cached(
        "SELECT m.display_name, r.reported_at_ms, coalesce(r.vantage, 'unknown'), r.results
         FROM health_reach r JOIN members m ON m.id = r.member_id
         WHERE r.state = 'reported' ORDER BY r.reported_at_ms DESC, r.id DESC LIMIT ?1",
    )?;
    let reports = stmt
        .query_map([REPORT_LIMIT], |r| {
            Ok(Report {
                by: r.get(0)?,
                at: r.get(1)?,
                vantage: r.get(2)?,
                results: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or(Value::Null),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(reports)
}

/// Just the owner check and the recent reports: all `save_checkpoint` needs
/// to evaluate the checks (no member counts, requests or storage policy).
fn load_recent_reports(db: &rusqlite::Connection, session: &str) -> Result<Vec<Report>> {
    owner(db, session)?;
    recent_reports(db)
}

fn stored(
    db: &mut rusqlite::Connection,
    session: &str,
    now: i64,
    presence_cutoff: i64,
) -> Result<Stored> {
    let tx = db.transaction()?;
    owner(&tx, session)?;
    let members: i64 =
        tx.query_row("SELECT count(*) FROM members WHERE removed_at IS NULL", [], |r| r.get(0))?;
    // Presence leases use the process-monotonic millisecond clock (`workspace_presence`).
    let (online, in_voice) = tx
        .prepare_cached(
            "SELECT count(DISTINCT s.member_id),
                    count(DISTINCT CASE WHEN p.voice_channel IS NOT NULL THEN s.member_id END)
             FROM workspace_presence p JOIN sessions s USING(token_hash)
             JOIN members m ON m.id = s.member_id WHERE m.removed_at IS NULL AND p.seen_at > ?1",
        )?
        .query_row([presence_cutoff], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
    let reports = recent_reports(&tx)?;
    let mut stmt = tx.prepare_cached(
        "SELECT r.id, m.display_name, r.state, r.requested_at_ms, r.answered_at_ms FROM health_reach r
         JOIN members m ON m.id = r.member_id
         WHERE (r.state = 'pending' AND r.requested_at_ms > ?1) OR (r.state = 'accepted' AND r.answered_at_ms > ?2)
            OR (r.state = 'declined' AND r.answered_at_ms > ?1)
         ORDER BY r.id DESC LIMIT 5",
    )?;
    let requests = stmt
        .query_map(params![now - REQUEST_TTL_MS, now - REPORT_TTL_MS], |r| {
            Ok(json!({"request_id": r.get::<_, i64>(0)?, "member": r.get::<_, String>(1)?,
                "state": r.get::<_, String>(2)?, "requested_at_ms": r.get::<_, i64>(3)?,
                "answered_at_ms": r.get::<_, Option<i64>>(4)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    let schema_version = crate::product::schema_version(&tx)?;
    let checkpoint = tx
        .query_row(
            "SELECT saved_at_ms, version, image_ref, checks, schema_version FROM health_checkpoint WHERE id = 1",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                ))
            },
        )
        .optional()?
        .map(|(saved_at_ms, version, image_ref, checks, cp_schema)| SavedCheckpoint {
            saved_at_ms,
            version,
            image_ref,
            schema_version: cp_schema.and_then(|v| u32::try_from(v).ok()),
            checks: serde_json::from_str(&checks).unwrap_or_default(),
        });
    tx.commit()?;
    let storage = crate::history::operator_policy(db)?;
    Ok(Stored {
        members,
        online,
        in_voice,
        reports,
        requests,
        schema_version,
        checkpoint,
        storage,
    })
}

fn listener_port(addr: Option<SocketAddr>) -> String {
    addr.map_or_else(|| "—".into(), |a| a.to_string())
}

fn check(
    id: impl Into<String>, label: &str, endpoint: impl Into<String>,
    state: &str, source: &str, detail: impl Into<String>,
) -> Check {
    Check {
        id: id.into(),
        label: label.into(),
        detail: detail.into(),
        endpoint: endpoint.into(),
        state: state.into(),
        source: source.into(),
        tested_by: None,
        tested_at_ms: None,
    }
}

/// Every check, newest outside result first, the host's own view otherwise.
fn checks(product: &Product, reports: &[Report], now: i64) -> Vec<Check> {
    let health = &product.health;
    let listeners = &product.listeners;
    let ep = endpoints(product);
    let report = reports.first();
    // A leg the app skipped, or the host saw but by design did not
    // answer, is no verdict either way.
    let verdict = |r: &Report, result: &Value| {
        let state = if result["untested"] == true {
            "untested"
        } else if now - r.at > STALE_MS {
            "stale"
        } else if result["ok"] == true {
            "ok"
        } else {
            "failed"
        };
        (
            state,
            result["detail"].as_str().map(str::to_owned),
            result["vantage"].as_str().map(str::to_owned),
        )
    };
    // A result counts only for the endpoint it tested: after a change it is
    // "not tested since the change" (untested), never a pass.
    let outside = |key: &str, current: Option<&str>| {
        report.and_then(|r| {
            let result = r.results.get(key).filter(|v| v.is_object())?;
            let tested_on = result["endpoint"].as_str();
            if current.is_none() || tested_on != current {
                let detail = match tested_on {
                    Some(old) => format!("not tested since the change · the last test was of {old}"),
                    None => "not tested since the change · the last test was of another endpoint".to_owned(),
                };
                return Some(("untested", Some(detail), None));
            }
            let (state, detail, vantage) = verdict(r, result);
            Some((state, detail, Some((r, vantage))))
        })
    };
    // Where this transport's probe came from; older reports have one
    // vantage for the whole report. Nothing for a result of another endpoint.
    let tested = |c: &mut Check, by: Option<(&Report, Option<String>)>| {
        let Some((r, vantage)) = by else { return };
        c.source = vantage.unwrap_or_else(|| r.vantage.clone());
        c.tested_by = Some(r.by.clone());
        c.tested_at_ms = Some(r.at);
    };
    let mut rows = Vec::new();

    // Public HTTPS: one row per configured HTTPS origin, each reading tied
    // to the exact origin the app tested.
    let https_origins = configured_https_origins(&health.origins);
    let web = listeners.http.or(listeners.https);
    let apply_direct_cert = |row: &mut Check| {
        if let Some(window) = listeners.https_certificate
            && !window.valid_now()
        {
            row.state = "failed".into();
            row.detail = "the direct HTTPS listener's certificate is not valid now".into();
            row.source = "server".into();
        }
    };
    if web.is_none() || https_origins.is_empty() {
        let fallback_endpoint = public_origin(product)
            .map(|(h, p)| format!("{h}:{p}"))
            .unwrap_or_else(|| "—".into());
        let detail = if web.is_none() {
            "web client off · set NOISE_WEB_HTTP_ADDR or NOISE_WEB_HTTPS_ADDR"
        } else {
            "no HTTPS origin in NOISE_WEB_ORIGINS · browsers need HTTPS for calls"
        };
        let mut https = check("https", "Public HTTPS", fallback_endpoint, "warn", "config", detail);
        apply_direct_cert(&mut https);
        rows.push(https);
    } else {
        let latest_other = report
            .and_then(|r| r.results.get("https"))
            .filter(|v| v.is_object())
            .and_then(|v| v["endpoint"].as_str())
            .filter(|e| !https_origins.iter().any(|(_, configured)| configured == e));
        for (origin, endpoint) in &https_origins {
            let mut https = check(format!("https:{endpoint}"), "Public HTTPS", endpoint.as_str(), "untested", "server", "");
            let matched = reports.iter().find_map(|r| {
                let result = r.results.get("https").filter(|v| v.is_object())?;
                (result["origin"].as_str() == Some(origin.as_str())).then_some((r, result))
            });
            if let Some((r, result)) = matched {
                let (state, detail, vantage) = verdict(r, result);
                https.state = state.into();
                https.detail = match (state, result["cert_not_after_ms"].as_i64()) {
                    ("failed" | "untested", _) => detail.unwrap_or_else(|| "no reply from outside".into()),
                    (_, Some(until)) => format!("your proxy · certificate valid {} days", ((until - now) / 86_400_000).max(0)),
                    _ => "reachable".into(),
                };
                tested(&mut https, Some((r, vantage)));
            } else if let Some(old) = latest_other {
                https.detail = format!("not tested since the change · the last test was of {old}");
            } else {
                https.detail = format!("listener {} · not tested from outside yet", listener_port(web));
            }
            apply_direct_cert(&mut https);
            rows.push(https);
        }
    }

    // Browser voice and video (WebRTC gateway).
    let webrtc_public = health.webrtc_public();
    let webrtc_ep = webrtc_public
        .map_or_else(|| "—".into(), |a| format!("{}/udp", a.port()));
    let mut webrtc = check("webrtc", "Browser voice and video", webrtc_ep, "untested", "server", "WebRTC");
    match (listeners.webrtc_udp, webrtc_public) {
        (None, _) => {
            webrtc.state = "warn".into();
            webrtc.detail = "off · set NOISE_RTC_ADDR to enable browser calls".into();
            webrtc.source = "config".into();
        }
        (Some(_), None) => {
            webrtc.state = "warn".into();
            webrtc.detail = "Waiting for a public IPv4 address · check DNS or set NOISE_RTC_PUBLIC_ADDR".into();
            webrtc.source = "config".into();
        }
        (Some(_), Some(_)) if health.gateway.upgrade().is_some_and(|g| g.dns_stale()) => {
            webrtc.state = "warn".into();
            webrtc.detail = "DNS has not confirmed the call address for 15 minutes. Check DNS or set NOISE_RTC_PUBLIC_ADDR before the address expires after 24 hours.".into();
            webrtc.source = "config".into();
        }
        (Some(_), Some(public)) if health::vantage(public.ip()) == "inside" => {
            webrtc.state = "warn".into();
            webrtc.detail = "NOISE_RTC_PUBLIC_ADDR is a private address · browsers outside your network cannot connect".into();
            webrtc.source = "config".into();
        }
        (Some(local), Some(_)) => {
            if let Some((state, detail, r)) = outside("webrtc", ep.webrtc.as_deref()) {
                webrtc.state = state.into();
                webrtc.detail = if matches!(state, "failed" | "untested") {
                    detail.unwrap_or_else(|| "no reply from outside · port forward missing?".into())
                } else {
                    "WebRTC".into()
                };
                tested(&mut webrtc, r);
            } else {
                webrtc.detail = format!("WebRTC · listening on {local} · not tested from outside yet");
            }
        }
    }
    rows.push(webrtc);

    // Windows app transport (the native endpoint).
    let transport = native_transport_name(product);
    let native_ep = match &health.native_public {
        Ok(Some((host, port))) => format!("{host}:{port}/{transport} (native)"),
        Ok(None) => format!("{NATIVE_PUBLIC_PORT}/{transport} (native)"),
        Err(_) => format!("invalid/{transport} (native)"),
    };
    let mut native = check(
        "native", "Windows app transport", native_ep, "untested", "server",
        format!("QUIC over {}", transport.to_uppercase()),
    );
    if let Err(why) = &health.native_public {
        native.detail = format!("untested: {why}");
        native.source = "config".into();
    } else if let Some((state, detail, r)) = outside("native", ep.native.as_deref()) {
        native.state = state.into();
        if matches!(state, "failed" | "untested") {
            native.detail = detail.unwrap_or_else(|| "no reply from outside · port forward missing?".into());
        }
        tested(&mut native, r);
    } else {
        native.detail = format!("listening on {} · not tested from outside yet", listeners.native);
    }
    rows.push(native);

    // Optional configuration.
    if product
        .ignored_forwarding
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        rows.push(check("forwarding", "Forwarded client IP ignored", "—", "warn", "config",
            "An untrusted peer sent forwarding headers. This may be a direct client. If you run a proxy, check NOISE_WEB_TRUSTED_PROXIES or clients may share a rate limit. Clears on restart."));
    }
    if !product.klipy.is_enabled() {
        rows.push(check("gifs", "GIF search is off", "—", "warn", "config", "optional · set NOISE_KLIPY_API_KEY"));
    }
    rows
}

async fn overview(product: &Arc<Product>, session: String) -> Result<Value> {
    let now = now_ms();
    let presence_cutoff = accounts::workspace_presence::cutoff_at(product.now_ms());
    let stored = product
        .with_read_db(move |db| stored(db, &session, now, presence_cutoff))
        .await?;
    let cached = product
        .health
        .volume
        .lock()
        .unwrap()
        .as_ref()
        .filter(|(at, _)| at.elapsed() < VOLUME_REUSE)
        .map(|(_, v)| v.clone());
    let volume = match cached {
        Some(volume) => volume,
        None => {
            // The directory walk and the write probe cost more than the rest
            // of the overview together: a poll right after another reuses it.
            let dir = product.directory.clone();
            let volume = tokio::task::spawn_blocking(move || health::volume_stat(&dir))
                .await
                .map_err(|_| anyhow!("request failed"))?;
            *product.health.volume.lock().unwrap() = Some((Instant::now(), volume.clone()));
            volume
        }
    };
    let health = &product.health;
    let (live_streams, viewers) = {
        let peers = product.live.lock().unwrap();
        let streams = peers
            .values()
            .filter(|p| {
                p.connection.close_reason().is_none()
                    && p.rendition_of.is_none()
                    && p.track.is_some_and(|(_, kind)| kind == "video")
            })
            .count();
        (streams, product.bandwidth.lock().unwrap().viewer_count())
    };
    let (series, peak, current_kbps, cpu_percent, cgroup) = {
        let s = health.sample.lock().unwrap();
        (
            s.history.series(now),
            s.history.peak(now),
            s.current_kbps,
            s.cpu_percent,
            s.cgroup.as_ref().map(|(_, c)| c.clone()),
        )
    };
    let checks = checks(product, &stored.reports, now);
    let summary = health::summarize(&checks);
    let latest = health.update.lock().await.as_ref().map(|(_, v)| v.clone());
    let latest_version = latest
        .as_ref()
        .filter(|u| u["newer"] == true)
        .and_then(|u| u["latest"].as_str().map(str::to_owned));
    let checkpoint_meta = stored.checkpoint.as_ref().map(|cp| health::CheckpointMeta {
        version: &cp.version,
        image_ref: cp.image_ref.as_deref(),
        schema_version: cp.schema_version,
    });
    let (steps, recovery) = health::render_steps_for(
        &health.deployment,
        health.image_ref.as_deref(),
        env!("CARGO_PKG_VERSION"),
        latest_version.as_deref(),
        &product.directory,
        stored.schema_version,
        checkpoint_meta,
    );
    let checkpoint = stored.checkpoint.map(|cp| {
        let worse = health::worse_than(&checks, &cp.checks);
        let (refreshable, stale_reason) = health::checkpoint_refreshable(
            env!("CARGO_PKG_VERSION"),
            stored.schema_version,
            &cp.version,
            cp.schema_version,
        );
        json!({
            "saved_at_ms": cp.saved_at_ms,
            "version": cp.version,
            "image_ref": cp.image_ref,
            "schema_version": cp.schema_version,
            "refreshable": refreshable,
            "stale_reason": stale_reason,
            "checks": cp.checks,
            "worse": worse,
        })
    });
    // DB and filesystem reads can span a relay tick. Export both histories
    // against the same fresh clock used by the dashboard's age filter.
    let now = now_ms();
    Ok(json!({
        "now_ms": now,
        "version": env!("CARGO_PKG_VERSION"),
        "schema_version": stored.schema_version,
        "image_ref": health.image_ref,
        "deployment": health.deployment,
        "started_at_ms": health.started_ms,
        "database_admission": {
            "read": product.read_stats.snapshot(),
            "write": product.write_stats.snapshot(),
        },
        "presence": {"members": stored.members, "online": stored.online, "in_voice": stored.in_voice,
            "live_streams": live_streams, "viewers": viewers},
        "video": {
            "current_kbps": current_kbps,
            // Payload delivered to viewers since the host started.
            "total_bytes": health.egress.total(),
            "budget_kbps": health.budget,
            "budget_source": health.budget_source,
            "bucket_ms": health::BUCKET_MS,
            "history": series,
            "peak": peak,
            "metrics": health.stream_metrics.snapshot(),
            "watch_samples": health.stream_metrics.recent(now.max(0) as u64),
            "client_samples": product.streaming.as_ref().map(|state| state.recent_quality(product.now_ms(), now)).unwrap_or_default(),
        },
        "container": {
            "source": cgroup.as_ref().map(|c| format!("cgroup v{}", c.version)),
            "cpu_percent": cpu_percent.map(|p| (p * 10.0).round() / 10.0),
            "memory_bytes": cgroup.as_ref().and_then(|c| c.memory_bytes),
            "memory_limit_bytes": cgroup.as_ref().and_then(|c| c.memory_limit_bytes),
        },
        "volume": volume,
        "storage": {"used_bytes": stored.storage.used_bytes, "max_total_bytes": stored.storage.max_total_bytes,
            "warning": stored.storage.storage_warning, "retention_secs": stored.storage.retention_secs},
        "checks": checks,
        "summary": summary,
        "reachability": {
            "last": stored.reports.first().map(|r| json!({"by": r.by, "at_ms": r.at, "vantage": r.vantage})),
            "open": stored.requests,
            "webrtc_tested": health.webrtc_public().is_some(),
        },
        "checkpoint": checkpoint,
        "recovery": recovery,
        "update": latest,
        "steps": steps,
    }))
}

async fn check_update(product: &Arc<Product>, session: String) -> Result<Value> {
    product
        .with_read_db(move |db| owner(db, &session).map(|_| ()))
        .await?;
    let fresh = || async {
        let cache = product.health.update.lock().await;
        cache
            .as_ref()
            .filter(|(at, _)| at.elapsed() < UPDATE_REUSE)
            .map(|(_, value)| value.clone())
    };
    if let Some(value) = fresh().await {
        return Ok(value);
    }
    // One fetch at a time; a click that waited here reuses its result. The
    // cache itself is not held during the fetch, so `overview` keeps reading it.
    let _flight = product.health.update_flight.lock().await;
    if let Some(value) = fresh().await {
        return Ok(value);
    }
    let current = env!("CARGO_PKG_VERSION");
    let value = match health::fetch_feed(&product.health.feed).await {
        Ok(feed) => match health::parse_release(&feed) {
            Some(release) => json!({
                "checked_at_ms": now_ms(),
                "current": current,
                "latest": release.version,
                "newer": health::newer(&release.version, current),
                "url": release.url,
                "published_at": release.published_at,
            }),
            None => json!({"checked_at_ms": now_ms(), "current": current, "error": "the release feed had no usable release"}),
        },
        Err(error) => json!({"checked_at_ms": now_ms(), "current": current,
            "error": format!("could not reach the release feed ({})", short_error(&error))}),
    };
    *product.health.update.lock().await = Some((Instant::now(), value.clone()));
    Ok(value)
}

fn short_error(error: &anyhow::Error) -> String {
    error.to_string().chars().filter(|c| !c.is_control()).take(80).collect()
}

async fn save_checkpoint(product: &Arc<Product>, session: String) -> Result<Value> {
    let now = now_ms();
    let read = session.clone();
    let reports = product
        .with_read_db(move |db| load_recent_reports(db, &read))
        .await?;
    let checks = checks(product, &reports, now);
    let text = serde_json::to_string(&checks)?;
    let image = product.health.image_ref.clone();
    let schema_version = product
        .with_write_db(move |db| {
            let tx = db.transaction()?;
            owner(&tx, &session)?;
            let schema_version = crate::product::schema_version(&tx)?;
            tx.execute(
                "INSERT INTO health_checkpoint(id, saved_at_ms, version, image_ref, checks, schema_version)
                 VALUES (1, ?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET saved_at_ms = excluded.saved_at_ms, version = excluded.version,
                   image_ref = excluded.image_ref, checks = excluded.checks, schema_version = excluded.schema_version",
                params![now, env!("CARGO_PKG_VERSION"), image, text, i64::from(schema_version)],
            )?;
            tx.commit()?;
            Ok(schema_version)
        })
        .await?;
    product.emit(ServerEvent::Health);
    Ok(json!({"saved_at_ms": now, "checks": checks.len(), "schema_version": schema_version}))
}
