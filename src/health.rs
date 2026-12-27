//! Server health for owners (UX work package 12): the parts that need no
//! running host, so they can be tested on their own.
//!
//! - [`EgressMeter`]: the video payload counter on the media path. One relaxed
//!   atomic add per frame delivered to a viewer; no lock.
//! - [`EgressHistory`]: 24 hours of that counter in 96 fixed 15-minute
//!   buckets, keyed by wall-clock bucket number, so a bucket rolls over by
//!   number and a gap (the host was down, or nothing was sampled) stays empty
//!   instead of being smeared over its neighbours.
//! - cgroup v2 / v1 parsing for the container's CPU and memory, the state
//!   volume's size, free space, last write and writability.
//! - `NOISE_DEPLOYMENT` / `NOISE_IMAGE_REF` and the update and recovery
//!   commands rendered from them; the release feed reply.
//! - Reachability probes run by a member's Windows app ([`probe`]) and the
//!   short-lived tokens that let the host recognise them ([`ProbeTokens`]).
//!
//! Nothing here returns an environment value other than the two documented
//! deployment variables, and only to the owner (see `product/health_api.rs`).
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};

pub mod probe;
pub mod restore;

/// Width of one history bucket.
pub const BUCKET_MS: i64 = 15 * 60 * 1000;
/// Buckets kept: 24 hours.
pub const BUCKETS: usize = 96;

// ---------------------------------------------------------------------------
// Egress counter and history
// ---------------------------------------------------------------------------

/// Video payload bytes delivered to viewers since the host started: frame
/// bytes as relayed (no QUIC, UDP, IP or RTP overhead), so the figure is in
/// the same unit as the payload budget. Native viewers are counted by the
/// relay after a frame's write completes; browser viewers by the WebRTC
/// gateway, after its send order admits a frame and the RTP writer accepts
/// it, so frames the gateway drops are not egress. The gateway's own loopback
/// leg to the relay and host-local rendition workers are never counted. The
/// meter lives for the whole process (`&'static`), so the per-frame paths
/// hold a plain reference: no reference count per frame.
#[derive(Default, Debug)]
pub struct EgressMeter {
    bytes: AtomicU64,
}

impl EgressMeter {
    #[inline]
    pub fn add(&self, bytes: usize) {
        self.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    pub fn total(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
}

/// One sample per watched video track per second. The leg number is a
/// process-local RTC counter, unrelated to a member or saved session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct WatchSample {
    pub at_ms: u64,
    pub leg: u64,
    pub track: u8,
    pub viewer_kbps: Option<u32>,
    pub queue_ms: u64,
    /// Largest primary queue age observed since the previous sample on this leg.
    pub peak_queue_ms: u64,
    pub queued_frames: usize,
    pub shedding: bool,
    pub discarded: u64,
    pub write_failures: u64,
    pub keyframe_requests: u64,
    pub last_keyframe_bytes: usize,
}

/// Atomic video transport counters shared by the WebRTC gateway and the
/// relay (`&'static`, same lifetime pattern as [`EgressMeter`]). Every update
/// is a relaxed atomic op so media hot paths take no locks.
#[derive(Default, Debug)]
pub struct StreamMetrics {
    samples: Mutex<std::collections::VecDeque<(Instant, WatchSample)>>,
    last_remb_kbps: AtomicU64,
    last_host_target_kbps: AtomicU64,
    last_viewer_bwe_kbps: AtomicU64,
    last_viewer_bwe_raw_kbps: AtomicU64,
    last_queue_delay_ms: AtomicU64,
    max_queue_delay_ms: AtomicU64,
    watch_shed_events: AtomicU64,
    watch_shed_frames: AtomicU64,
    publish_queue_drops: AtomicU64,
    publish_in_flight_drops: AtomicU64,
    relay_read_drops: AtomicU64,
    relay_full_drops: AtomicU64,
    relay_delivery_drops: AtomicU64,
    relay_unconfirmed_deliveries: AtomicU64,
    watch_queue_drops: AtomicU64,
    watch_order_gaps: AtomicU64,
    publish_plis_sent: AtomicU64,
    publish_plis_coalesced: AtomicU64,
    watch_keyframe_requests: AtomicU64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct StreamMetricsSnapshot {
    pub remb_kbps: u64,
    pub host_target_kbps: u64,
    pub viewer_bwe_kbps: u64,
    pub viewer_bwe_raw_kbps: u64,
    pub queue_delay_ms: u64,
    pub max_queue_delay_ms: u64,
    pub shed_events: u64,
    pub shed_frames: u64,
    pub publish_queue_drops: u64,
    pub publish_in_flight_drops: u64,
    pub relay_read_drops: u64,
    pub relay_full_drops: u64,
    pub relay_delivery_drops: u64,
    pub relay_unconfirmed_deliveries: u64,
    pub watch_queue_drops: u64,
    pub watch_order_gaps: u64,
    pub publish_plis_sent: u64,
    pub publish_plis_coalesced: u64,
    pub watch_keyframe_requests: u64,
}

impl StreamMetrics {
    #[inline]
    pub fn set_remb_kbps(&self, kbps: u32) {
        self.last_remb_kbps.store(u64::from(kbps), Ordering::Relaxed);
    }

    #[inline]
    pub fn set_host_target_kbps(&self, kbps: u32) {
        self.last_host_target_kbps
            .store(u64::from(kbps), Ordering::Relaxed);
    }

    #[inline]
    pub fn set_viewer_bwe_kbps(&self, scaled_kbps: u32, raw_kbps: u64) {
        self.last_viewer_bwe_kbps
            .store(u64::from(scaled_kbps), Ordering::Relaxed);
        self.last_viewer_bwe_raw_kbps
            .store(raw_kbps, Ordering::Relaxed);
    }

    #[inline]
    pub fn record_queue_delay_ms(&self, delay_ms: u64) {
        self.last_queue_delay_ms.store(delay_ms, Ordering::Relaxed);
        self.max_queue_delay_ms.fetch_max(delay_ms, Ordering::Relaxed);
    }

    #[inline]
    pub fn inc_watch_shed_events(&self) {
        self.watch_shed_events.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn inc_watch_shed_frames(&self) {
        self.watch_shed_frames.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn inc_publish_queue_drops(&self) {
        self.publish_queue_drops.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn inc_publish_in_flight_drops(&self) {
        self.publish_in_flight_drops.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn inc_relay_read_drops(&self) {
        self.relay_read_drops.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn inc_relay_full_drops(&self) {
        self.relay_full_drops.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn inc_relay_delivery_drops(&self) {
        self.relay_delivery_drops.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn inc_relay_unconfirmed_deliveries(&self) {
        self.relay_unconfirmed_deliveries
            .fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn inc_watch_queue_drops(&self) {
        self.watch_queue_drops.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn inc_watch_order_gaps(&self) {
        self.watch_order_gaps.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn inc_publish_plis_sent(&self) {
        self.publish_plis_sent.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn inc_publish_plis_coalesced(&self) {
        self.publish_plis_coalesced.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn inc_watch_keyframe_requests(&self) {
        self.watch_keyframe_requests.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn sample(&self, sample: WatchSample) -> bool {
        // Never block a media shard behind an owner dashboard read.
        if let Ok(mut samples) = self.samples.try_lock() {
            if samples.len() == 256 {
                samples.pop_front();
            }
            samples.push_back((Instant::now(), sample));
            return true;
        }
        false
    }

    // Keep the wall timestamp for display only. Retention uses insertion
    // order and elapsed time, even across a system clock correction.
    pub(crate) fn expire_samples(&self, now: Instant) {
        let mut samples = self.samples.lock().unwrap();
        while samples.front().is_some_and(|(at, _)| now.saturating_duration_since(*at) >= Duration::from_secs(300)) {
            samples.pop_front();
        }
    }

    pub(crate) fn recent(&self, wall_ms: u64) -> Vec<WatchSample> {
        self.recent_at(Instant::now(), wall_ms)
    }

    fn recent_at(&self, now: Instant, wall_ms: u64) -> Vec<WatchSample> {
        self.expire_samples(now);
        self.samples.lock().unwrap().iter().map(|(at, sample)| {
            let mut row = *sample;
            let elapsed = now.saturating_duration_since(*at).as_millis() as u64;
            let estimated = wall_ms.saturating_sub(elapsed);
            // Keep stable timestamps across polls, except for samples racing
            // the overview clock or a clock adjustment of a full sample or more.
            if row.at_ms > wall_ms || row.at_ms.abs_diff(estimated) >= 1_000 {
                row.at_ms = estimated;
            }
            row
        }).collect()
    }

    pub fn snapshot(&self) -> StreamMetricsSnapshot {
        StreamMetricsSnapshot {
            remb_kbps: self.last_remb_kbps.load(Ordering::Relaxed),
            host_target_kbps: self.last_host_target_kbps.load(Ordering::Relaxed),
            viewer_bwe_kbps: self.last_viewer_bwe_kbps.load(Ordering::Relaxed),
            viewer_bwe_raw_kbps: self.last_viewer_bwe_raw_kbps.load(Ordering::Relaxed),
            queue_delay_ms: self.last_queue_delay_ms.load(Ordering::Relaxed),
            max_queue_delay_ms: self.max_queue_delay_ms.load(Ordering::Relaxed),
            shed_events: self.watch_shed_events.load(Ordering::Relaxed),
            shed_frames: self.watch_shed_frames.load(Ordering::Relaxed),
            publish_queue_drops: self.publish_queue_drops.load(Ordering::Relaxed),
            publish_in_flight_drops: self.publish_in_flight_drops.load(Ordering::Relaxed),
            relay_read_drops: self.relay_read_drops.load(Ordering::Relaxed),
            relay_full_drops: self.relay_full_drops.load(Ordering::Relaxed),
            relay_delivery_drops: self.relay_delivery_drops.load(Ordering::Relaxed),
            relay_unconfirmed_deliveries: self.relay_unconfirmed_deliveries.load(Ordering::Relaxed),
            watch_queue_drops: self.watch_queue_drops.load(Ordering::Relaxed),
            watch_order_gaps: self.watch_order_gaps.load(Ordering::Relaxed),
            publish_plis_sent: self.publish_plis_sent.load(Ordering::Relaxed),
            publish_plis_coalesced: self.publish_plis_coalesced.load(Ordering::Relaxed),
            watch_keyframe_requests: self.watch_keyframe_requests.load(Ordering::Relaxed),
        }
    }
}

/// One history bucket: bytes counted in it and the time actually sampled in
/// it, so a bucket the host was up for only part of reports the rate over
/// that part instead of an underestimate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Bucket {
    /// Wall-clock bucket number: `unix_ms / BUCKET_MS`.
    pub index: i64,
    pub bytes: u64,
    pub covered_ms: u64,
}

impl Bucket {
    /// Average payload rate over the sampled part of the bucket, in decimal
    /// kbps (bytes · 8 / ms = kbit/s).
    pub fn kbps(&self) -> Option<u64> {
        (self.covered_ms > 0).then(|| self.bytes.saturating_mul(8) / self.covered_ms)
    }
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Point {
    pub start_ms: i64,
    /// `None`: nothing was sampled in this bucket (the host was down).
    pub kbps: Option<u64>,
}

/// A ring of [`BUCKETS`] buckets addressed by bucket number modulo the ring
/// size. A slot whose stored number is not the one asked for is stale and
/// reads as empty, so rollover needs no sweep. A second ring holds what
/// the database last confirmed for each slot: a bucket whose figures differ
/// is dirty and stays [`EgressHistory::pending`] until a save succeeds.
#[derive(Debug)]
pub struct EgressHistory {
    slots: [Bucket; BUCKETS],
    saved: [Bucket; BUCKETS],
    /// The newest bucket number written. Never goes back: a wall clock that
    /// steps backwards keeps adding to the newest bucket.
    latest: i64,
}

impl Default for EgressHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl EgressHistory {
    pub fn new() -> Self {
        Self {
            slots: [Bucket {
                index: i64::MIN,
                ..Bucket::default()
            }; BUCKETS],
            saved: [Bucket {
                index: i64::MIN,
                ..Bucket::default()
            }; BUCKETS],
            latest: i64::MIN,
        }
    }

    fn slot(index: i64) -> usize {
        index.rem_euclid(BUCKETS as i64) as usize
    }

    /// Add one sample: `bytes` delivered over the last `covered_ms`, at wall
    /// time `now_ms`. The whole sample goes to the bucket `now_ms` falls in
    /// (samples are 10 s against 15-minute buckets). Returns the bucket that
    /// was current before, when this sample rolled over into a new one, so
    /// the caller can persist it.
    pub fn record(&mut self, now_ms: i64, bytes: u64, covered_ms: u64) -> Option<Bucket> {
        let index = now_ms.div_euclid(BUCKET_MS).max(self.latest);
        let finished = (self.latest != i64::MIN && index != self.latest)
            .then(|| self.get(self.latest))
            .flatten();
        let slot = &mut self.slots[Self::slot(index)];
        if slot.index != index {
            *slot = Bucket {
                index,
                bytes: 0,
                covered_ms: 0,
            };
        }
        slot.bytes = slot.bytes.saturating_add(bytes);
        slot.covered_ms = (slot.covered_ms + covered_ms).min(BUCKET_MS as u64);
        self.latest = index;
        finished
    }

    /// Put back buckets saved by an earlier run. Rows outside the window
    /// ending at `now_ms` are ignored. A bucket this run already recorded
    /// gets the saved figures added: the saved row and this run's samples
    /// never overlap in time, so a restart within one bucket loses neither.
    pub fn restore(&mut self, rows: impl IntoIterator<Item = Bucket>, now_ms: i64) {
        let end = now_ms.div_euclid(BUCKET_MS).max(self.latest);
        for row in rows {
            if row.index > end || row.index <= end - BUCKETS as i64 {
                continue;
            }
            let slot = &mut self.slots[Self::slot(row.index)];
            if slot.index == row.index {
                slot.bytes = slot.bytes.saturating_add(row.bytes);
                slot.covered_ms = (slot.covered_ms + row.covered_ms).min(BUCKET_MS as u64);
            } else {
                *slot = Bucket {
                    covered_ms: row.covered_ms.min(BUCKET_MS as u64),
                    ..row
                };
            }
            // The database holds `row`: a slot equal to it is clean, one this
            // run added to is dirty until saved.
            self.saved[Self::slot(row.index)] = row;
        }
    }

    /// Buckets in the window ending at `now_ms` whose figures the database
    /// does not hold yet: the current one while it grows, and any earlier
    /// one whose save failed.
    pub fn pending(&self, now_ms: i64) -> Vec<Bucket> {
        self.rows(now_ms)
            .into_iter()
            .filter(|b| self.saved[Self::slot(b.index)] != *b)
            .collect()
    }

    /// Whether a bucket before the current one is still unsaved.
    pub fn behind(&self, now_ms: i64) -> bool {
        self.pending(now_ms).iter().any(|b| b.index != self.latest)
    }

    /// `rows` were committed: they are clean unless they grew since.
    pub fn mark_saved(&mut self, rows: &[Bucket]) {
        for row in rows {
            self.saved[Self::slot(row.index)] = *row;
        }
    }

    pub fn get(&self, index: i64) -> Option<Bucket> {
        let slot = self.slots[Self::slot(index)];
        (slot.index == index).then_some(slot)
    }

    /// The newest bucket, if any sample was recorded or restored.
    pub fn current(&self) -> Option<Bucket> {
        (self.latest != i64::MIN).then(|| self.get(self.latest)).flatten()
    }

    fn end(&self, now_ms: i64) -> i64 {
        now_ms.div_euclid(BUCKET_MS).max(self.latest)
    }

    /// The last 24 hours, oldest first: always [`BUCKETS`] points, the last
    /// one being the bucket `now_ms` falls in.
    pub fn series(&self, now_ms: i64) -> Vec<Point> {
        let end = self.end(now_ms);
        (end - BUCKETS as i64 + 1..=end)
            .map(|index| Point {
                start_ms: index * BUCKET_MS,
                kbps: self.get(index).and_then(|b| b.kbps()),
            })
            .collect()
    }

    /// The highest bucket average in the window, and when that bucket began.
    /// The first of equal peaks wins.
    pub fn peak(&self, now_ms: i64) -> Option<Point> {
        self.series(now_ms)
            .into_iter()
            .filter(|p| p.kbps.is_some())
            .fold(None, |best: Option<Point>, p| match &best {
                Some(b) if b.kbps >= p.kbps => best,
                _ => Some(p),
            })
    }

    /// Buckets worth saving: those inside the window ending at `now_ms`.
    pub fn rows(&self, now_ms: i64) -> Vec<Bucket> {
        let end = self.end(now_ms);
        (end - BUCKETS as i64 + 1..=end)
            .filter_map(|index| self.get(index))
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

/// Tables for the health page. Additive; created on every start.
pub fn schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS health_egress(
            bucket INTEGER PRIMARY KEY,
            bytes INTEGER NOT NULL,
            covered_ms INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS health_checkpoint(
            id INTEGER PRIMARY KEY CHECK(id = 1),
            saved_at_ms INTEGER NOT NULL,
            version TEXT NOT NULL,
            image_ref TEXT,
            checks TEXT NOT NULL,
            schema_version INTEGER
        );
        CREATE TABLE IF NOT EXISTS health_reach(
            id INTEGER PRIMARY KEY,
            member_id INTEGER NOT NULL REFERENCES members(id),
            requested_by INTEGER NOT NULL REFERENCES members(id),
            requested_at_ms INTEGER NOT NULL,
            state TEXT NOT NULL CHECK(state IN ('pending','accepted','declined','reported','expired')),
            answered_at_ms INTEGER,
            reported_at_ms INTEGER,
            vantage TEXT CHECK(vantage IS NULL OR vantage IN ('outside','inside','unknown')),
            results TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_health_reach_member ON health_reach(member_id, state);
        CREATE INDEX IF NOT EXISTS idx_health_reach_reported ON health_reach(state, reported_at_ms DESC, id DESC);",
    )?;
    let has_schema_version: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('health_checkpoint') WHERE name = 'schema_version')",
        [],
        |r| r.get(0),
    )?;
    if !has_schema_version {
        db.execute(
            "ALTER TABLE health_checkpoint ADD COLUMN schema_version INTEGER",
            [],
        )?;
    }
    Ok(())
}

pub fn save_buckets(db: &Connection, rows: &[Bucket], now_ms: i64) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    for row in rows {
        tx.execute(
            "INSERT INTO health_egress(bucket, bytes, covered_ms) VALUES (?1, ?2, ?3)
             ON CONFLICT(bucket) DO UPDATE SET bytes = excluded.bytes, covered_ms = excluded.covered_ms",
            params![row.index, row.bytes as i64, row.covered_ms as i64],
        )?;
    }
    tx.execute(
        "DELETE FROM health_egress WHERE bucket <= ?1",
        [now_ms.div_euclid(BUCKET_MS) - BUCKETS as i64],
    )?;
    tx.commit()?;
    Ok(())
}

pub fn load_buckets(db: &Connection, now_ms: i64) -> Result<Vec<Bucket>> {
    let mut stmt = db.prepare(
        "SELECT bucket, bytes, covered_ms FROM health_egress WHERE bucket > ?1 ORDER BY bucket",
    )?;
    let rows = stmt
        .query_map([now_ms.div_euclid(BUCKET_MS) - BUCKETS as i64], |r| {
            Ok(Bucket {
                index: r.get(0)?,
                bytes: r.get::<_, i64>(1)?.max(0) as u64,
                covered_ms: r.get::<_, i64>(2)?.max(0) as u64,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Whether `member` is the server owner (and not removed).
pub fn is_owner(db: &Connection, member: i64) -> Result<bool> {
    Ok(db
        .query_row(
            "SELECT rank = 'owner' FROM members WHERE id = ?1 AND removed_at IS NULL",
            [member],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

// ---------------------------------------------------------------------------
// cgroup CPU and memory
// ---------------------------------------------------------------------------

/// One reading of the process's cgroup. Every figure is optional: a file the
/// kernel or runtime does not provide reads as unknown.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct CgroupSample {
    /// 1 or 2.
    pub version: u8,
    /// Cumulative CPU time used by the group, in microseconds.
    pub cpu_usage_usec: Option<u64>,
    /// CPU limit in cores (`cpu.max` / CFS quota), when one is set.
    pub cpu_limit_cores: Option<f64>,
    /// Memory in use without the inactive page cache, as `docker stats`
    /// reports it.
    pub memory_bytes: Option<u64>,
    /// Memory limit, when one is set.
    pub memory_limit_bytes: Option<u64>,
}

/// Locate this process's cgroup under `root` (normally `/sys/fs/cgroup`)
/// from the text of `/proc/self/cgroup`, and read it. `None` when no cgroup
/// is found (not Linux, or no cgroup filesystem mounted).
pub fn read_cgroup(root: &Path, proc_self_cgroup: &str) -> Option<CgroupSample> {
    let mut v2_path = None;
    let mut v1: HashMap<&str, &str> = HashMap::new();
    for line in proc_self_cgroup.lines() {
        let mut parts = line.splitn(3, ':');
        let (Some(id), Some(controllers), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if id == "0" && controllers.is_empty() {
            v2_path = Some(path);
        } else {
            for controller in controllers.split(',') {
                v1.insert(controller, path);
            }
        }
    }
    // A group directory, falling back to the mount root: with a cgroup
    // namespace (Docker's default on v2) the group is the root itself, and
    // an outer path from /proc/self/cgroup does not exist inside.
    let group = |base: &Path, path: &str, probe: &str| {
        let nested = base.join(path.trim_start_matches('/'));
        if nested.join(probe).is_file() {
            nested
        } else {
            base.to_path_buf()
        }
    };
    if v1.contains_key("memory") || v1.contains_key("cpuacct") || v1.contains_key("cpu") {
        // The quota (cpu) and the usage (cpuacct) may be co-mounted
        // (`cpu,cpuacct`) or mounted apart (`cpu` and `cpuacct`), each with
        // its own group path: resolve them independently.
        let controller = |names: &[&str], key: &str, probe: &str| {
            names
                .iter()
                .map(|name| root.join(name))
                .find(|dir| dir.is_dir())
                .map(|base| group(&base, v1.get(key).copied().unwrap_or("/"), probe))
        };
        let quota_dir = controller(&["cpu,cpuacct", "cpuacct,cpu", "cpu"], "cpu", "cpu.cfs_quota_us");
        let usage_dir = controller(&["cpu,cpuacct", "cpuacct,cpu", "cpuacct"], "cpuacct", "cpuacct.usage");
        let memory_dir = root.join("memory").is_dir().then(|| {
            group(
                &root.join("memory"),
                v1.get("memory").copied().unwrap_or("/"),
                "memory.usage_in_bytes",
            )
        });
        if quota_dir.is_none() && usage_dir.is_none() && memory_dir.is_none() {
            return None;
        }
        let read = |dir: &Option<std::path::PathBuf>, file: &str| {
            dir.as_ref().and_then(|d| number(&d.join(file)))
        };
        let quota = read(&quota_dir, "cpu.cfs_quota_us");
        let period = read(&quota_dir, "cpu.cfs_period_us");
        let usage = read(&memory_dir, "memory.usage_in_bytes");
        let inactive = memory_dir
            .as_ref()
            .and_then(|d| stat_value(&d.join("memory.stat"), "total_inactive_file"));
        return Some(CgroupSample {
            version: 1,
            cpu_usage_usec: read(&usage_dir, "cpuacct.usage").map(|ns| ns / 1000),
            // A negative quota (-1, no limit) does not parse as u64.
            cpu_limit_cores: match (quota, period) {
                (Some(q), Some(p)) if q > 0 && p > 0 => Some(q as f64 / p as f64),
                _ => None,
            },
            memory_bytes: usage.map(|u| u.saturating_sub(inactive.unwrap_or(0))),
            memory_limit_bytes: read(&memory_dir, "memory.limit_in_bytes").filter(|&l| l < 1 << 60),
        });
    }
    let path = v2_path?;
    let dir = group(root, path, "cpu.stat");
    if !dir.join("cpu.stat").is_file() && !dir.join("memory.current").is_file() {
        return None;
    }
    let current = number(&dir.join("memory.current"));
    let inactive = stat_value(&dir.join("memory.stat"), "inactive_file");
    Some(CgroupSample {
        version: 2,
        cpu_usage_usec: stat_value(&dir.join("cpu.stat"), "usage_usec"),
        cpu_limit_cores: std::fs::read_to_string(dir.join("cpu.max"))
            .ok()
            .and_then(|text| {
                let mut parts = text.split_whitespace();
                let quota: u64 = parts.next()?.parse().ok()?;
                let period: u64 = parts.next()?.parse().ok()?;
                (quota > 0 && period > 0).then(|| quota as f64 / period as f64)
            }),
        memory_bytes: current.map(|c| c.saturating_sub(inactive.unwrap_or(0))),
        memory_limit_bytes: number(&dir.join("memory.max")),
    })
}

fn number(path: &Path) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn stat_value(path: &Path, key: &str) -> Option<u64> {
    std::fs::read_to_string(path)
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix(' ')?.trim().parse().ok())
}

/// This process's cgroup, on Linux. Elsewhere (Windows dev hosts) unknown.
pub fn current_cgroup() -> Option<CgroupSample> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let text = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    read_cgroup(Path::new("/sys/fs/cgroup"), &text)
}

/// CPU use between two readings, as a percentage of the group's limit, or
/// of all cores the process may use when no limit is set.
pub fn cpu_percent(
    before: &CgroupSample,
    after: &CgroupSample,
    elapsed: Duration,
    cores: f64,
) -> Option<f64> {
    let used = after.cpu_usage_usec?.checked_sub(before.cpu_usage_usec?)? as f64;
    let wall = elapsed.as_micros() as f64;
    let cores = after.cpu_limit_cores.unwrap_or(cores);
    (wall > 0.0 && cores > 0.0).then(|| (used / wall / cores * 100.0).clamp(0.0, 100.0))
}

// ---------------------------------------------------------------------------
// State volume
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize)]
pub struct VolumeStat {
    /// Bytes in Noise's state directory (the database, its journal, the
    /// identity and calibration files).
    pub data_bytes: u64,
    /// Free and total bytes of the filesystem holding it (Unix only).
    pub free_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    /// A file could be created and removed in the state directory just now.
    pub writable: bool,
    /// Newest modification time of the database files.
    pub last_write_ms: Option<i64>,
}

pub fn volume_stat(dir: &Path) -> VolumeStat {
    let mut stat = VolumeStat::default();
    // Bounded walk: the state directory is small and shallow.
    let mut pending = vec![(dir.to_path_buf(), 0u8)];
    let mut seen = 0usize;
    while let Some((path, depth)) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > 20_000 {
                break;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() && depth < 4 {
                pending.push((entry.path(), depth + 1));
            } else if meta.is_file() {
                stat.data_bytes += meta.len();
                if depth == 0
                    && entry.file_name().to_string_lossy().starts_with("noise.sqlite3")
                    && let Ok(modified) = meta.modified()
                    && let Ok(since) = modified.duration_since(std::time::UNIX_EPOCH)
                {
                    let ms = since.as_millis() as i64;
                    stat.last_write_ms = Some(stat.last_write_ms.map_or(ms, |m| m.max(ms)));
                }
            }
        }
    }
    stat.writable = tempfile::Builder::new()
        .prefix(crate::product::HEALTH_PROBE_PREFIX)
        .tempfile_in(dir)
        .is_ok();
    #[cfg(unix)]
    if let Some((free, total)) = statvfs(dir) {
        stat.free_bytes = Some(free);
        stat.total_bytes = Some(total);
    }
    stat
}

#[cfg(unix)]
fn statvfs(dir: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut out: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is a NUL-terminated string and `out` a valid buffer.
    if unsafe { libc::statvfs(path.as_ptr(), &mut out) } != 0 {
        return None;
    }
    let unit = out.f_frsize as u64;
    Some((
        (out.f_bavail as u64).saturating_mul(unit),
        (out.f_blocks as u64).saturating_mul(unit),
    ))
}

// ---------------------------------------------------------------------------
// Deployment, image and the commands rendered from them
// ---------------------------------------------------------------------------

/// How this host was deployed, from `NOISE_DEPLOYMENT`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Deployment {
    /// `compose:<service>[:<env-file>]`, e.g. `compose:server:../host.env`.
    Compose {
        service: String,
        env_file: Option<String>,
    },
    /// The bundled Compose stack with its Nginx Proxy Manager overlay.
    ComposeProxy {
        service: String,
        env_file: Option<String>,
    },
    /// `docker[:<container>[:<volume>]]`, e.g. `docker:noise-dev:noise-dev-state`.
    Docker {
        container: Option<String>,
        volume: Option<String>,
    },
    /// Not set, or not understood (`invalid`): generic docker steps.
    Unknown { invalid: bool },
}

fn safe_word(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// A path the steps can show: printable, of sane length. Spaces, quotes and
/// shell characters are fine: every value is quoted with [`sh_quote`].
fn printable_path(value: &str) -> bool {
    (1..=400).contains(&value.len()) && !value.chars().any(char::is_control)
}

/// A Docker volume name or bind-mount host path usable in `-v <volume>:<mount>`.
fn valid_data_volume(value: &str) -> bool {
    printable_path(value) && !value.contains(':')
}

/// Parse an optional standalone data volume name / host bind path (`NOISE_DATA_VOLUME`).
pub fn parse_data_volume(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    valid_data_volume(raw).then(|| raw.to_owned())
}

/// Quote `value` as one POSIX shell word: single quotes, with each `'`
/// written as `'\''`. Every value the steps interpolate goes through this.
pub fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

pub fn parse_deployment(raw: Option<&str>) -> Deployment {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Deployment::Unknown { invalid: false };
    };
    let mut parts = raw.splitn(3, ':');
    match (parts.next(), parts.next(), parts.next()) {
        (Some("compose"), service, env_file) => {
            let service = service.filter(|s| !s.is_empty()).unwrap_or("server");
            let env_file = env_file.filter(|s| !s.is_empty());
            if safe_word(service) && env_file.is_none_or(printable_path) {
                Deployment::Compose {
                    service: service.to_owned(),
                    env_file: env_file.map(str::to_owned),
                }
            } else {
                Deployment::Unknown { invalid: true }
            }
        }
        (Some("docker"), container, volume) => {
            let container = container.filter(|s| !s.is_empty());
            let volume = volume.filter(|s| !s.is_empty());
            if container.is_none_or(safe_word) && volume.is_none_or(valid_data_volume) {
                Deployment::Docker {
                    container: container.map(str::to_owned),
                    volume: volume.map(str::to_owned),
                }
            } else {
                Deployment::Unknown { invalid: true }
            }
        }
        _ => Deployment::Unknown { invalid: true },
    }
}

/// `NOISE_IMAGE_REF`, when it is a plausible image reference.
pub fn parse_image_ref(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    ((1..=255).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/' | b':' | b'@')))
    .then(|| raw.to_owned())
}

/// `MAJOR.MINOR.PATCH` with an optional leading `v`.
pub fn parse_version(raw: &str) -> Option<[u64; 3]> {
    let raw = raw.trim().trim_start_matches('v');
    let mut out = [0u64; 3];
    let mut parts = raw.split('.');
    for slot in &mut out {
        let part = parts.next()?;
        if part.is_empty() || part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// The reference for `version` of the same image, when the running reference
/// is tagged with a release version (`…/noise:1.4.4` → `…/noise:1.4.5`).
pub fn image_for(image_ref: Option<&str>, version: &str) -> Option<String> {
    let image_ref = image_ref?;
    if image_ref.contains('@') {
        return None;
    }
    let (repo, tag) = image_ref.rsplit_once(':')?;
    (!repo.is_empty() && !repo.ends_with('/') && !tag.contains('/') && parse_version(tag).is_some())
        .then(|| format!("{repo}:{version}"))
}

/// Which recovery flow applies for the current checkpoint and data schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryKind {
    /// Data schema has not changed since the checkpoint: stop and start the
    /// checkpoint's pinned image, keeping live data.
    Restart,
    /// Data schema changed after the checkpoint (or is unknown): check the
    /// checkpoint's backup, stop, restore it, and start the checkpoint's
    /// pinned image.
    Restore,
}

/// Which recovery flow is rendered for "copy and keep outside Noise" before
/// an upgrade (covering both post-upgrade outcomes even if the server fails
/// to start).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyRecoveryKind {
    /// Checkpoint has a recorded `schema_version`: stop, run
    /// `noise-server restore <archive> --if-schema-newer-than <M>`, and start
    /// the pinned rollback image (keeps live data if schema <= M, restores
    /// backup if schema > M or no live database exists).
    Conditional,
    /// No checkpoint or legacy checkpoint without a recorded `schema_version`:
    /// unconditional restore flow.
    Restore,
}

/// Saved checkpoint metadata used to choose the recovery target and flow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointMeta<'a> {
    pub version: &'a str,
    pub image_ref: Option<&'a str>,
    pub schema_version: Option<u32>,
}

/// Whether a saved checkpoint should be offered for refresh, and why.
/// Returns `(refreshable, stale_reason)`.
pub fn checkpoint_refreshable(
    running_version: &str,
    current_schema: u32,
    checkpoint_version: &str,
    checkpoint_schema: Option<u32>,
) -> (bool, Option<String>) {
    match checkpoint_schema {
        None if checkpoint_version == running_version => (
            true,
            Some("saved without a data schema version; save again to record it".into()),
        ),
        None => (
            true,
            Some(format!(
                "saved on Noise {checkpoint_version} without a data schema version (running {running_version})"
            )),
        ),
        Some(_) if checkpoint_version != running_version => (
            true,
            Some(format!(
                "saved on Noise {checkpoint_version} (running {running_version})"
            )),
        ),
        Some(m) if m != current_schema => (
            true,
            Some(format!(
                "saved at schema {m} (current schema is {current_schema})"
            )),
        ),
        Some(_) => (false, None),
    }
}

/// One recovery step on the page, copied on its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RecoveryStep {
    /// `recover` for Compose; `script` and `recover` for standalone Docker.
    pub id: &'static str,
    pub label: String,
    pub command: String,
    /// Optional follow-up step.
    pub optional: bool,
}

/// Recovery plan returned in `overview.recovery`: which flow applies now, why,
/// what version/image/backup it targets, the steps for what applies now, and
/// the adaptive "copy and keep" steps for pre-upgrade recovery.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RecoveryPlan {
    /// What applies NOW: `"restart"` ("Roll back") or `"restore"` ("Roll back and restore data").
    pub kind: RecoveryKind,
    /// Human-readable flow title: `"Roll back"` or `"Roll back and restore data"`.
    pub label: &'static str,
    /// Short explanation of why `kind` was chosen.
    pub reason: String,
    /// Version recovery targets (the checkpoint's version, or running version
    /// when no checkpoint has been saved yet).
    pub target_version: String,
    /// Image reference for `target_version`, when known.
    pub target_image: Option<String>,
    /// Local Docker tag pinned before the upgrade (`noise:rollback`).
    pub pinned_tag: &'static str,
    /// Backup filename for `target_version` (`noise-data-<target_version>.tgz`).
    pub backup_file: String,
    /// Host's current data schema version (migration level).
    pub schema_version: u32,
    /// Data schema version recorded in the checkpoint, or `null` if unknown.
    pub checkpoint_schema_version: Option<u32>,
    /// Recovery text for what applies NOW (comments + command for Compose, or
    /// `noise-recover.sh` for standalone Docker). Matches `steps.recovery`.
    pub text: String,
    /// The steps for what applies NOW, each with its own command. Matches
    /// `steps.recovery_steps`.
    pub steps: Vec<RecoveryStep>,
    /// Which flow the pre-upgrade "copy and keep" instructions use:
    /// `"conditional"` when `checkpoint_schema_version` is known, or
    /// `"restore"` for a legacy checkpoint / no checkpoint.
    pub copy_kind: CopyRecoveryKind,
    /// Instructions to copy and keep outside Noise before upgrading: covers
    /// BOTH outcomes (same schema and migrated schema) when `copy_kind` is
    /// `"conditional"`, or unconditional restore when `"restore"`.
    pub copy_text: String,
    /// Step breakdown corresponding to `copy_text`.
    pub copy_steps: Vec<RecoveryStep>,
}

/// Update and recovery commands for the detected deployment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Steps {
    /// Generic docker steps (no usable `NOISE_DEPLOYMENT`): placeholders in
    /// angle brackets must be filled in.
    pub generic: bool,
    /// The host's state directory is not a path inside a container (a host
    /// run outside Docker): the commands show a placeholder for it.
    pub state_placeholder: bool,
    /// A container started with `docker run` (or an unknown deployment):
    /// the update needs the options it was started with, and the recovery
    /// script takes the container's name and those options as arguments.
    pub template: bool,
    /// Where to run them.
    pub run_from: String,
    /// Pins the running image ID as `noise:rollback`.
    pub pin: String,
    pub stop: String,
    pub backup: String,
    /// What to change to select the new version (a sentence).
    pub set_image: String,
    pub update: String,
    /// The recovery steps as one text to keep outside Noise: comments and
    /// the recovery command (compose), or the recovery script (`docker
    /// run`). Matches [`RecoveryPlan::text`].
    pub recovery: String,
    /// The same steps for the page, each with its own command. Matches
    /// [`RecoveryPlan::steps`].
    pub recovery_steps: Vec<RecoveryStep>,
}

/// Choose the recovery flow (`Restart` vs `Restore`), reason, and target
/// version/image from the running host and optional saved checkpoint.
fn plan_recovery(
    running_version: &str,
    running_image_ref: Option<&str>,
    current_schema: u32,
    checkpoint: Option<CheckpointMeta<'_>>,
) -> (RecoveryKind, String, String, Option<String>, Option<u32>) {
    let Some(cp) = checkpoint else {
        return (
            RecoveryKind::Restore,
            "no checkpoint has been saved yet, so restoring the backup is the safe choice".into(),
            running_version.to_owned(),
            parse_image_ref(running_image_ref),
            None,
        );
    };
    let target_version = if safe_word(cp.version) {
        cp.version.to_owned()
    } else {
        running_version.to_owned()
    };
    let target_image = parse_image_ref(cp.image_ref)
        .or_else(|| image_for(running_image_ref, &target_version));
    let (kind, reason) = match cp.schema_version {
        Some(m) if m == current_schema => (
            RecoveryKind::Restart,
            format!(
                "the data schema (schema {current_schema}) has not changed since your {target_version} checkpoint; your data is kept"
            ),
        ),
        Some(m) if current_schema > m => (
            RecoveryKind::Restore,
            format!(
                "the data was upgraded to schema {current_schema} after your {target_version} checkpoint at schema {m}"
            ),
        ),
        Some(m) => (
            RecoveryKind::Restore,
            format!(
                "the data schema (schema {current_schema}) differs from your {target_version} checkpoint at schema {m}, so restoring the backup is the safe choice"
            ),
        ),
        None => (
            RecoveryKind::Restore,
            format!(
                "your {target_version} checkpoint has no recorded schema version, so restoring the backup is the safe choice"
            ),
        ),
    };
    (kind, reason, target_version, target_image, cp.schema_version)
}

/// Render the update steps and the recovery plan without a saved checkpoint
/// (safe default: restore flow targeting `current`).
pub fn render_steps(
    deployment: &Deployment,
    image_ref: Option<&str>,
    current: &str,
    latest: Option<&str>,
    state_dir: &Path,
) -> Steps {
    render_steps_for(
        deployment,
        image_ref,
        current,
        latest,
        state_dir,
        crate::product::DATA_SCHEMA_VERSION,
        None,
    )
    .0
}

const RESTORE_RERUN_NOTE: &str = "# If a previous restore of this backup was interrupted, rerunning finishes it and continues. If a restore of a different backup was interrupted, it finishes that one and exits with status 3 without starting the server; rerun once more to apply this backup. Restoring the same backup again while the live files still match and remain writable is a no-op.\n";
const STANDALONE_USAGE_COMMENT: &str = "#   sh noise-recover.sh <container> <the docker run options it was started with: ports, -v/--mount for /data or /data/identity, -e ...>\n";

/// Render both the update steps (targeting `current` → `latest`) and the
/// recovery plan (targeting `checkpoint`, or `current` when no checkpoint is
/// saved).
///
/// - When `checkpoint.schema_version == Some(current_schema)`, recovery uses
///   [`RecoveryKind::Restart`] ("Roll back"): stop and start the pinned
///   checkpoint image (`noise:rollback`), keeping live data.
/// - When the schema changed or is unknown (including an old checkpoint
///   without a schema version), recovery uses [`RecoveryKind::Restore`]
///   ("Roll back and restore data"): check the checkpoint's backup while the
///   server still runs, stop, run `noise-server restore` (setting live data
///   aside, never deleting it), and start the pinned checkpoint image.
///
/// Every interpolated value is quoted with [`sh_quote`].
pub fn render_steps_for(
    deployment: &Deployment,
    image_ref: Option<&str>,
    current: &str,
    latest: Option<&str>,
    state_dir: &Path,
    current_schema: u32,
    checkpoint: Option<CheckpointMeta<'_>>,
) -> (Steps, RecoveryPlan) {
    // The backup holds the state directory relative to its parent, so the
    // restore replaces exactly that directory. A path that is not a
    // container path (a host running outside Docker) gets a placeholder.
    let state_path = state_dir
        .to_str()
        .map(|s| s.trim_end_matches('/'))
        .filter(|s| s.starts_with('/') && s.len() > 1 && printable_path(s))
        .map(str::to_owned);
    let known_state = state_path.is_some();
    let state = state_path.unwrap_or_else(|| "<the state directory in the container, e.g. /data/identity>".to_owned());
    let (parent, name) = match state.rsplit_once('/') {
        Some(("", name)) if known_state => ("/".to_owned(), name.to_owned()),
        Some((parent, name)) if known_state => (parent.to_owned(), name.to_owned()),
        _ => ("<its parent folder>".to_owned(), "<its name>".to_owned()),
    };
    let current_archive = format!("noise-data-{current}.tgz");
    let in_current_backup = sh_quote(&format!("/backup/{current_archive}"));
    let new_ref = latest.and_then(|v| image_for(image_ref, v));
    let new_image = match (&new_ref, latest) {
        (Some(r), _) => r.clone(),
        (None, Some(v)) => format!("<the {v} image>"),
        (None, None) => "<the new image>".to_owned(),
    };
    let (kind, reason, target_version, target_image, checkpoint_schema_version) =
        plan_recovery(current, image_ref, current_schema, checkpoint);
    let flow_label = match kind {
        RecoveryKind::Restart => "Roll back",
        RecoveryKind::Restore => "Roll back and restore data",
    };
    let recovery_archive = format!("noise-data-{target_version}.tgz");
    let in_recovery_backup = sh_quote(&format!("/backup/{recovery_archive}"));
    let target_image_line = target_image
        .as_deref()
        .map(|r| format!(" ({r})"))
        .unwrap_or_default();
    let state_q = sh_quote(&state);
    let parent_q = sh_quote(&parent);
    let name_q = sh_quote(&name);
    // Runtime files the host creates, restore bookkeeping, and writability
    // probe files (including under `client/`) stay out of the backup.
    let mut excludes = String::new();
    for entry in crate::product::RUNTIME_FILES.iter().copied().chain([
        ".pre-restore-*",
        ".restore-*",
        ".health-probe*",
        "client/.restore-write-probe-*",
    ]) {
        use std::fmt::Write;
        let _ = write!(excludes, " --exclude {}", sh_quote(&format!("{name}/{entry}")));
    }
    let backup_cmd = |mount: String| format!(
        "docker run --rm {mount} -v \"$PWD:/backup\" busybox tar czf {in_current_backup} -C {parent_q}{excludes} {name_q}"
    );
    let pin_cmd = |target: &str| {
        format!("docker tag \"$(docker inspect -f '{{{{.Image}}}}' {target})\" noise:rollback")
    };
    let step = |id, label, command| RecoveryStep { id, label, command, optional: false };
    let recovery_header = format!(
        "# Noise recovery ({flow_label}): back to {target_version}{target_image_line}.\n\
         # Reason: {reason}.\n"
    );
    let cond_header = |cp: u32| format!(
        "# Noise recovery (Roll back; restores backup only if schema > {cp}): back to {target_version}{target_image_line}.\n"
    );
    let recover_label = match kind {
        RecoveryKind::Restart => format!("Stop and start {target_version} (keeps your data)"),
        RecoveryKind::Restore => format!("Check {recovery_archive}, stop, restore and start {target_version}"),
    };
    let cond_label = |cp: u32| format!(
        "Stop, restore {recovery_archive} if schema > {cp}, and start {target_version}"
    );
    let (steps, copy_kind, copy_text, copy_steps) = match deployment {
        Deployment::Compose { service, env_file } | Deployment::ComposeProxy { service, env_file } => {
            let env = env_file.as_deref().map(|f| format!(" --env-file {}", sh_quote(f))).unwrap_or_default();
            let env_where = env_file
                .as_deref()
                .map(|f| format!("in {f}"))
                .unwrap_or_else(|| "in .env next to compose.yaml".to_owned());
            let files = if matches!(deployment, Deployment::ComposeProxy { .. }) {
                " -f compose.yaml -f compose.proxy.yaml"
            } else {
                ""
            };
            let dc = format!("docker compose{env}{files}");
            let svc = sh_quote(service);
            let container = format!("\"$({dc} ps -aq {svc})\"");
            let rollback = format!("NOISE_IMAGE=noise:rollback {dc}");
            let up = format!("{rollback} up -d --wait --pull never --no-build {svc}");
            let keep_note = target_image
                .as_deref()
                .map(|r| format!("# To keep {target_version} on later restarts, set NOISE_IMAGE={r} {env_where}.\n"))
                .unwrap_or_default();
            let run_from = "the folder with compose.yaml".to_owned();
            let restore_cmd = |args: &str| {
                format!("{rollback} run --rm --no-deps -v \"$PWD:/backup:ro\" {svc} restore {state_q} {args}")
            };
            let (recover, recovery) = match kind {
                RecoveryKind::Restart => {
                    let cmd = format!("{dc} stop {svc} \\\n  && {up}");
                    let text = format!(
                        "{recovery_header}\
                         # Run it from {run_from} when calls break or a check is worse than the checkpoint.\n\
                         # It stops the server and starts the pinned {target_version} image (noise:rollback), keeping your data, and waits until it is healthy.\n\
                         {keep_note}\
                         {cmd}\n"
                    );
                    (cmd, text)
                }
                RecoveryKind::Restore => {
                    let cmd = format!(
                        "{check} \\\n  && {dc} stop {svc} \\\n  && {run} \\\n  && {up}",
                        check = restore_cmd(&format!("{in_recovery_backup} --check")),
                        run = restore_cmd(&in_recovery_backup),
                    );
                    let text = format!(
                        "{recovery_header}\
                         # Run it from {run_from}, next to {recovery_archive}, when calls break or a check is worse than the checkpoint.\n\
                         # It checks {recovery_archive} while the server runs, then stops it, restores and starts the pinned {target_version} image (noise:rollback), waiting until it is healthy.\n\
                         # Each step runs only if the one before worked. The data it replaces is set aside, never deleted.\n\
                         {RESTORE_RERUN_NOTE}\
                         {keep_note}\
                         {cmd}\n"
                    );
                    (cmd, text)
                }
            };
            let recovery_steps = vec![step("recover", recover_label, recover)];
            let (copy_kind, copy_text, copy_steps) = match checkpoint_schema_version {
                Some(cp_schema) => {
                    let cond_restore = restore_cmd(&format!("{in_recovery_backup} --if-schema-newer-than {cp_schema}"));
                    let cmd = format!("{dc} stop {svc} \\\n  && {cond_restore} \\\n  && {up}");
                    let text = format!(
                        "{}\
                         # Run it from {run_from}, next to {recovery_archive}, if the upgrade fails to start, calls break, or a check is worse than the checkpoint.\n\
                         # It stops the server, restores {recovery_archive} only if the live data schema is newer than {cp_schema} (or if the live database is missing or unreadable; otherwise keeps your data), and starts the pinned {target_version} image (noise:rollback), waiting until it is healthy.\n\
                         # Each step runs only if the one before worked. Any data it replaces is set aside, never deleted.\n\
                         {RESTORE_RERUN_NOTE}\
                         {keep_note}\
                         {cmd}\n",
                        cond_header(cp_schema),
                    );
                    (CopyRecoveryKind::Conditional, text, vec![step("recover", cond_label(cp_schema), cmd)])
                }
                None => (CopyRecoveryKind::Restore, recovery.clone(), recovery_steps.clone()),
            };
            let steps = Steps {
                generic: false,
                state_placeholder: !known_state,
                template: false,
                pin: pin_cmd(&container),
                stop: format!("{dc} stop {svc}"),
                backup: backup_cmd(format!("--volumes-from {container}")),
                set_image: format!("Set NOISE_IMAGE={new_image} {env_where}."),
                update: format!("{dc} up -d --pull always {svc}"),
                run_from,
                recovery,
                recovery_steps,
            };
            (steps, copy_kind, copy_text, copy_steps)
        }
        Deployment::Docker { .. } | Deployment::Unknown { .. } => {
            let (known, volume) = match deployment {
                Deployment::Docker { container, volume } => (container.clone(), volume.clone()),
                _ => (None, None),
            };
            let c = known.as_deref().map(sh_quote).unwrap_or_else(|| "<container>".to_owned());
            let vol_q = volume.as_deref().map(sh_quote).unwrap_or_else(|| "''".to_owned());
            let run_from = "the folder on the Docker host where you keep the backup".to_owned();
            let usage = format!("sh noise-recover.sh {c} <the docker run options it was started with>");
            let standalone_helpers = format!(
                "data_mount={parent_q}\n\
                 state_mount={state_q}\n\
                 data_volume={vol_q}\n\
                 [ \"$#\" -ge 2 ] || fail \"usage: sh noise-recover.sh <container> <docker run options>. Nothing was changed.\"\n\
                 container=$1; shift\n\
                 image=noise:rollback\n\
                 container_state() {{\n\
                   if out=$(docker container inspect -f '{{{{.State.Running}}}}' \"$container\" 2>&1); then\n\
                     printf '%s\\n' \"$out\"\n\
                     return 0\n\
                   fi\n\
                   case \"$out\" in\n\
                     *\"No such container\"*|*\"No such object\"*|*\"no such container\"*|*\"no such object\"*)\n\
                       printf 'missing\\n'\n\
                       return 0 ;;\n\
                     *)\n\
                       echo \"Noise recovery: could not inspect $container: $out\" >&2\n\
                       return 1 ;;\n\
                   esac\n\
                 }}\n\
                 stop_if_running() {{\n\
                   st=$(container_state)\n\
                   case \"$st\" in\n\
                     true*) docker stop \"$container\" ;;\n\
                   esac\n\
                 }}\n\
                 rm_if_present() {{\n\
                   st=$(container_state)\n\
                   case \"$st\" in\n\
                     missing) ;;\n\
                     *) docker rm \"$container\" ;;\n\
                   esac\n\
                 }}\n\
                 mount_flag=\n\
                 mount_spec=\n\
                 has_data_mount=0\n\
                 match_v_mount() {{\n\
                   case \"$1\" in\n\
                     *:\"$data_mount\"|*:\"$data_mount\":*|*:\"$state_mount\"|*:\"$state_mount\":*)\n\
                       mount_flag=-v; mount_spec=$1; has_data_mount=1 ;;\n\
                   esac\n\
                 }}\n\
                 match_m_mount() {{\n\
                   case \",$1,\" in\n\
                     *,target=\"$data_mount\",*|*,dst=\"$data_mount\",*|*,destination=\"$data_mount\",*|*,target=\"$state_mount\",*|*,dst=\"$state_mount\",*|*,destination=\"$state_mount\",*)\n\
                       mount_flag=--mount; mount_spec=$1; has_data_mount=1 ;;\n\
                   esac\n\
                 }}\n\
                 resolve_mount() {{\n\
                   expect=\n\
                   for a in \"$@\"; do\n\
                     if [ -n \"$expect\" ]; then\n\
                       case \"$expect\" in\n\
                         v) match_v_mount \"$a\" ;;\n\
                         m) match_m_mount \"$a\" ;;\n\
                       esac\n\
                       expect=\n\
                       continue\n\
                     fi\n\
                     case \"$a\" in\n\
                       -v|--volume) expect=v ;;\n\
                       --mount) expect=m ;;\n\
                       -v=*|--volume=*) match_v_mount \"${{a#*=}}\" ;;\n\
                       --mount=*) match_m_mount \"${{a#*=}}\" ;;\n\
                     esac\n\
                   done\n\
                   if [ -z \"$mount_spec\" ] && [ -n \"$data_volume\" ]; then\n\
                     mount_flag=-v\n\
                     mount_spec=\"$data_volume:$data_mount\"\n\
                   fi\n\
                 }}\n\
                 resolve_mount \"$@\"\n\
                 start_container() {{\n\
                   if [ \"$has_data_mount\" -eq 1 ] || [ -z \"$data_volume\" ]; then\n\
                     docker run -d --name \"$container\" \"$@\" \"$image\"\n\
                   else\n\
                     docker run -d --name \"$container\" -v \"$data_volume:$data_mount\" \"$@\" \"$image\"\n\
                   fi\n\
                 }}\n"
            );
            let restore_mount_guard = "\
                 [ -n \"$mount_spec\" ] || fail \"no data volume for $data_mount or $state_mount: pass -v <volume>:$data_mount or -v <volume>:$state_mount (or --mount source=<volume>,target=...) in the docker run options, or set NOISE_DEPLOYMENT=docker:<container>:<volume>. Nothing was changed.\"\n\
                 restore() { docker run --rm \"$mount_flag\" \"$mount_spec\" -v \"$PWD:/backup:ro\" \"$image\" restore \"$state\" \"$@\"; }\n";
            let archive_q = sh_quote(&recovery_archive);
            let standalone_script = |header: &str, vars: &str, pre_stop: &str, post_stop: &str| format!(
                "{header}\
                 set -eu\n\
                 fail() {{ echo \"Noise recovery: $*\" >&2; exit 1; }}\n\
                 {vars}\
                 {standalone_helpers}\
                 {pre_stop}\
                 stop_if_running\n\
                 {post_stop}\
                 rm_if_present\n\
                 start_container \"$@\"\n\
                 echo \"Noise recovery: $container is starting $image ({target_version}).\"\n"
            );
            let standalone_restore_script = |header: String, schema_line: &str, pre_stop_check: &str, restore_cmd: &str| {
                standalone_script(
                    &format!("{header}{RESTORE_RERUN_NOTE}"),
                    &format!("state={state_q}\nbackup={archive_q}\n{schema_line}"),
                    &format!("{restore_mount_guard}{pre_stop_check}"),
                    &format!(
                        "rc=0\n\
                         {restore_cmd} || rc=$?\n\
                         if [ \"$rc\" -eq 3 ]; then\n\
                           echo \"Noise recovery: finished an earlier interrupted restore; $backup was NOT applied. Run this command again to apply $backup.\" >&2\n\
                           exit 3\n\
                         elif [ \"$rc\" -ne 0 ]; then\n\
                           if [ \"$(container_state)\" != missing ]; then\n\
                             fail \"the restore failed; nothing was changed. Start it again with: docker start $container\"\n\
                           else\n\
                             fail \"the restore failed; nothing was changed.\"\n\
                           fi\n\
                         fi\n"
                    ),
                )
            };
            let standalone_steps = |script: &str, label: String| vec![
                step("script", "Save as noise-recover.sh".to_owned(), script.to_owned()),
                step("recover", label, usage.clone()),
            ];
            let script = match kind {
                RecoveryKind::Restart => standalone_script(
                    &format!(
                        "{recovery_header}\
                         # Save as noise-recover.sh in {run_from}. Use it when calls break or a check is worse than the checkpoint.\n\
                         # Stop the container (if running), remove it (if present), and start the pinned {target_version} image (noise:rollback), keeping your data:\n\
                         {STANDALONE_USAGE_COMMENT}\
                         # Each option stays one argument. Safe to rerun from any state; your data volume is kept untouched.\n"
                    ),
                    "",
                    "",
                    "",
                ),
                RecoveryKind::Restore => standalone_restore_script(
                    format!(
                        "{recovery_header}\
                         # Save as noise-recover.sh in {run_from}, next to {recovery_archive}. Use it when calls break or a check is worse than the checkpoint.\n\
                         # Restore {recovery_archive} and start the pinned {target_version} image (noise:rollback):\n\
                         {STANDALONE_USAGE_COMMENT}\
                         # Each option stays one argument. Safe to rerun from any state (even if the container was already removed); the data it replaces is set aside, never deleted.\n"
                    ),
                    "",
                    "[ -s \"$backup\" ] || fail \"$backup is not in $PWD. Nothing was changed.\"\n\
                     restore \"/backup/$backup\" --check || fail \"the backup is not usable. Nothing was changed.\"\n",
                    "restore \"/backup/$backup\"",
                ),
            };
            let recovery_steps = standalone_steps(&script, recover_label);
            let (copy_kind, copy_text, copy_steps) = match checkpoint_schema_version {
                Some(cp_schema) => {
                    let cond_script = standalone_restore_script(
                        format!(
                            "{}\
                             # Save as noise-recover.sh in {run_from}, next to {recovery_archive}.\n\
                             # Use it if the upgrade fails to start, calls break, or a check is worse than the checkpoint.\n\
                             # Stop the container (if running), restore {recovery_archive} only if the live data schema is newer than {cp_schema} (or if the live database is missing or unreadable; otherwise keep your data), and start the pinned {target_version} image (noise:rollback):\n\
                             {STANDALONE_USAGE_COMMENT}\
                             # Each option stays one argument. Safe to rerun from any state (even if the container was already removed); any data it replaces is set aside, never deleted.\n",
                            cond_header(cp_schema),
                        ),
                        &format!("schema={cp_schema}\n"),
                        "",
                        "restore \"/backup/$backup\" --if-schema-newer-than \"$schema\"",
                    );
                    let list = standalone_steps(&cond_script, cond_label(cp_schema));
                    (CopyRecoveryKind::Conditional, cond_script, list)
                }
                None => (CopyRecoveryKind::Restore, script.clone(), recovery_steps.clone()),
            };
            let standalone_backup = match (&volume, known_state) {
                (Some(vol), true) => backup_cmd(format!("-v {}", sh_quote(&format!("{vol}:{parent}")))),
                _ => backup_cmd(format!("--volumes-from {c}")),
            };
            let steps = Steps {
                generic: known.is_none(),
                state_placeholder: !known_state,
                template: true,
                pin: pin_cmd(&c),
                stop: format!("docker stop {c}"),
                backup: standalone_backup,
                set_image: format!("Use {new_image} for the new container."),
                update: format!("docker rm {c} && docker run -d --name {c} <the options it was started with> {new_image}"),
                run_from,
                recovery: script,
                recovery_steps,
            };
            (steps, copy_kind, copy_text, copy_steps)
        }
    };
    let plan = RecoveryPlan {
        kind,
        label: flow_label,
        reason,
        target_version,
        target_image,
        pinned_tag: "noise:rollback",
        backup_file: recovery_archive,
        schema_version: current_schema,
        checkpoint_schema_version,
        text: steps.recovery.clone(),
        steps: steps.recovery_steps.clone(),
        copy_kind,
        copy_text,
        copy_steps,
    };
    (steps, plan)
}

/// The release feed's latest release (GitHub's `releases/latest` shape).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Release {
    pub version: String,
    pub url: Option<String>,
    pub published_at: Option<String>,
}

pub fn parse_release(feed: &Value) -> Option<Release> {
    let tag = feed.get("tag_name")?.as_str()?;
    let [a, b, c] = parse_version(tag)?;
    if feed.get("draft").and_then(Value::as_bool) == Some(true)
        || feed.get("prerelease").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    Some(Release {
        version: format!("{a}.{b}.{c}"),
        url: feed
            .get("html_url")
            .and_then(Value::as_str)
            .filter(|u| u.starts_with("https://github.com/") && u.len() <= 300)
            .map(str::to_owned),
        published_at: feed
            .get("published_at")
            .and_then(Value::as_str)
            .filter(|s| s.len() <= 40)
            .map(str::to_owned),
    })
}

pub fn newer(latest: &str, current: &str) -> bool {
    matches!((parse_version(latest), parse_version(current)), (Some(l), Some(c)) if l > c)
}

pub const DEFAULT_FEED: &str = "https://api.github.com/repos/jmpijll/noise/releases/latest";
const FEED_LIMIT: usize = 512 * 1024;
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const NOISE_USER_AGENT: &str = concat!("Noise/", env!("CARGO_PKG_VERSION"));

pub(crate) struct ExchangeOpts<'a> {
    pub body: Option<Vec<u8>>,
    pub accept: &'a str,
    pub user_agent: &'a str,
    pub limit: usize,
    pub timeout: Duration,
    pub pin: Option<&'a str>,
}

/// Fetch the release feed. HTTPS with the bundled web roots; plain HTTP
/// only to 127.0.0.1 / localhost (tests and local mirrors).
pub async fn fetch_feed(url: &str) -> Result<Value> {
    let (status, data) = exchange(url, None, "application/vnd.github+json", FEED_LIMIT).await?;
    anyhow::ensure!((200..300).contains(&status), "release feed answered HTTP {status}");
    Ok(serde_json::from_slice(&data)?)
}

/// Whether `host` (as in a URL) names this machine.
pub(crate) fn loopback_host(host: &str) -> bool {
    host == "localhost"
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// One HTTP/1.1 request: GET, or a JSON POST when `body` is given. HTTPS
/// with the bundled web roots; plain HTTP only to a loopback host. Returns
/// the status and at most `limit` body bytes.
pub(crate) async fn exchange(
    url: &str,
    body: Option<Vec<u8>>,
    accept: &str,
    limit: usize,
) -> Result<(u16, Vec<u8>)> {
    exchange_with(url, body, accept, limit, None).await
}

/// The outbound HTTPS client configuration (system-independent web roots),
/// built once: the root store and provider setup are not free per call.
pub(crate) fn web_tls() -> Result<tokio_rustls::TlsConnector> {
    static WEB_TLS: std::sync::OnceLock<tokio_rustls::TlsConnector> = std::sync::OnceLock::new();
    if let Some(connector) = WEB_TLS.get() {
        return Ok(connector.clone());
    }
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
    Ok(WEB_TLS.get_or_init(|| connector).clone())
}

/// [`exchange`] with the page's `X-Noise-Server-Pin` header: the Windows
/// app's own `/api/v1/request` calls for a page's session (WP8 streaming
/// writes), so the host refuses them when its identity changed, as it
/// refuses the page.
pub(crate) async fn exchange_with(
    url: &str,
    body: Option<Vec<u8>>,
    accept: &str,
    limit: usize,
    pin: Option<&str>,
) -> Result<(u16, Vec<u8>)> {
    exchange_opts(
        url,
        ExchangeOpts {
            body,
            accept,
            user_agent: NOISE_USER_AGENT,
            limit,
            timeout: EXCHANGE_TIMEOUT,
            pin,
        },
    )
    .await
}

/// Shared outbound HTTP/1.1 + `rustls`/`webpki-roots` request helper used by
/// health checks, outside probes, KLIPY GIF proxy, and the desktop updater.
pub(crate) async fn exchange_opts(url: &str, opts: ExchangeOpts<'_>) -> Result<(u16, Vec<u8>)> {
    let (status, data, _) = exchange_with_location(url, opts).await?;
    Ok((status, data))
}

// Never follow redirects implicitly. Only the desktop updater needs Location
// and it checks the exact HTTPS destination before making another request.
pub(crate) async fn exchange_with_location(url: &str, opts: ExchangeOpts<'_>) -> Result<(u16, Vec<u8>, Option<String>)> {
    use http_body_util::{BodyExt, Full};
    use hyper::{Request, Uri};
    use hyper_util::rt::TokioIo;
    let uri: Uri = url.parse().map_err(|_| anyhow::anyhow!("invalid URL"))?;
    let host = uri.host().ok_or_else(|| anyhow::anyhow!("URL has no host"))?.to_owned();
    let https = match uri.scheme_str() {
        Some("https") => true,
        Some("http") if loopback_host(&host) => false,
        _ => bail!("HTTPS is required"),
    };
    let port = uri.port_u16().unwrap_or(if https { 443 } else { 80 });
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let host_header = if (https && port == 443) || (!https && port == 80) {
        host.clone()
    } else {
        format!("{host}:{port}")
    };
    let dial = host.trim_start_matches('[').trim_end_matches(']').to_owned();
    let work = async {
        let tcp = tokio::net::TcpStream::connect((dial.as_str(), port)).await?;
        let mut request = Request::builder()
            .uri(path)
            .header("Host", host_header)
            .header("Accept", opts.accept)
            .header("Accept-Encoding", "identity")
            .header("User-Agent", opts.user_agent)
            .header("Connection", "close");
        if let Some(pin) = opts.pin {
            request = request.header("X-Noise-Server-Pin", pin);
        }
        if opts.body.is_some() {
            request = request
                .method("POST")
                .header("Content-Type", "application/json");
        }
        let request = request.body(Full::new(bytes::Bytes::from(opts.body.unwrap_or_default())))?;
        let response = if https {
            let name = rustls::pki_types::ServerName::try_from(dial.clone())?;
            let tls = web_tls()?.connect(name, tcp).await?;
            let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls)).await?;
            tokio::spawn(conn);
            sender.send_request(request).await?
        } else {
            let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tcp)).await?;
            tokio::spawn(conn);
            sender.send_request(request).await?
        };
        let status = response.status().as_u16();
        let location = response.headers().get(hyper::header::LOCATION).and_then(|v| v.to_str().ok()).map(str::to_owned);
        let mut body = response.into_body();
        let mut data = Vec::new();
        while let Some(frame) = body.frame().await {
            if let Some(chunk) = frame?.data_ref() {
                anyhow::ensure!(data.len() + chunk.len() <= opts.limit, "response too large");
                data.extend_from_slice(chunk);
            }
        }
        Ok::<_, anyhow::Error>((status, data, location))
    };
    tokio::time::timeout(opts.timeout, work)
        .await
        .map_err(|_| anyhow::anyhow!("timed out"))?
}

// ---------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------

/// A check row. `state`: `ok`, `warn` (optional or advisory), `failed`,
/// `untested` (never tested from outside) or `stale` (outside result over
/// 24 hours old). `source`: `outside` / `inside` (a member's Windows app,
/// classified by the address its probe came from), `server` (the host
/// looked at its own listener) or `config`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct Check {
    pub id: String,
    pub label: String,
    pub detail: String,
    pub endpoint: String,
    pub state: String,
    pub source: String,
    pub tested_by: Option<String>,
    pub tested_at_ms: Option<i64>,
}

/// Rank used to compare a check with its checkpoint: higher is better.
pub fn rank(state: &str) -> u8 {
    match state {
        "ok" => 4,
        "warn" => 3,
        "stale" => 2,
        "untested" => 1,
        _ => 0,
    }
}

/// The summary pill, derived from the checks only.
pub fn summarize(checks: &[Check]) -> Value {
    let count = |s: &str| checks.iter().filter(|c| c.state == s).count();
    let (failed, untested, stale, warn) = (count("failed"), count("untested"), count("stale"), count("warn"));
    let plural = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let (state, text) = if failed > 0 {
        ("failed", plural(failed, "check failed", "checks failed"))
    } else if untested > 0 {
        ("untested", plural(untested, "check untested", "checks untested"))
    } else if stale > 0 {
        ("stale", plural(stale, "check over 24 h old", "checks over 24 h old"))
    } else if warn > 0 {
        ("warn", plural(warn, "notice", "notices"))
    } else {
        ("ok", "all checks pass".to_owned())
    };
    json!({"state": state, "text": text, "failed": failed, "untested": untested, "stale": stale, "warn": warn})
}

/// Whether `check` is the legacy positional `"https"` ID from checkpoints
/// saved before per-origin `"https:<host>:<port>"` IDs were introduced.
fn is_legacy_https(c: &Check) -> bool {
    c.id == "https" && c.source != "config"
}

/// The check kind for a known comparable check ID, or `None` for unknown or
/// legacy positional IDs (which are never comparable).
fn check_kind(c: &Check) -> Option<&'static str> {
    if is_legacy_https(c) {
        return None;
    }
    if c.id.starts_with("https:") && c.id.len() > "https:".len() {
        Some("https")
    } else if c.id == "https" {
        Some("https_config")
    } else if c.id == "webrtc" {
        Some("webrtc")
    } else if c.id == "native" {
        Some("native")
    } else if c.id == "gifs" {
        Some("gifs")
    } else {
        None
    }
}

/// Checks that are worse now than in the checkpoint:
///
/// - A check present in both snapshots whose rank dropped (including `ok` → `untested`).
/// - A known comparable check that was `ok` in the checkpoint and is now missing.
/// - A new `failed` check whose kind (e.g. `https:*`) had any passing (`ok`)
///   check in the checkpoint.
///
/// Unknown IDs and legacy positional `"https"` IDs (`source != "config"`) are
/// treated as not comparable, never as downgrades.
pub fn worse_than(now: &[Check], checkpoint: &[Check]) -> Vec<String> {
    let mut worse = Vec::new();
    let mut push = |id: &str| {
        if !worse.iter().any(|existing| existing == id) {
            worse.push(id.to_owned());
        }
    };
    for c in now {
        let Some(kind) = check_kind(c) else {
            continue;
        };
        if let Some(old) = checkpoint.iter().find(|old| old.id == c.id) {
            if check_kind(old) != Some(kind) {
                continue;
            }
            if rank(&c.state) < rank(&old.state) {
                push(&c.id);
            }
        } else if c.state == "failed"
            && checkpoint.iter().any(|old| check_kind(old) == Some(kind) && old.state == "ok")
        {
            push(&c.id);
        }
    }
    for old in checkpoint {
        if old.state == "ok"
            && check_kind(old).is_some()
            && !now.iter().any(|c| c.id == old.id)
        {
            push(&old.id);
        }
    }
    worse
}

/// Where a probe came from, from the address the host saw. The address
/// itself is never stored.
pub fn vantage(ip: IpAddr) -> &'static str {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    };
    let inside = match ip {
        IpAddr::V4(v4) => {
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                // 100.64.0.0/10, carrier-grade NAT: not reachable from outside.
                || (v4.octets()[0] == 100 && v4.octets()[1] & 0xc0 == 64)
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    };
    if inside { "inside" } else { "outside" }
}

// ---------------------------------------------------------------------------
// Probe tokens
// ---------------------------------------------------------------------------

/// Magic prefix of the WebRTC-port probe datagram. The datagram proves the
/// sender holds the request's token without carrying it:
/// `magic(12) | id(8) | nonce(16) | mac(16)`, where `id` names the token
/// (HMAC of a constant) and `mac` is an HMAC of the fresh nonce, both keyed
/// with the token. The reply ([`PROBE_REPLY`]) has the same size and layout
/// with its own MAC, so it is never larger than its request and proves the
/// host holds the token too.
pub const PROBE_MAGIC: &[u8; 12] = b"NOISE-REACH2";
pub const PROBE_REPLY: &[u8; 12] = b"NOISE-REACH@";
pub const PROBE_LEN: usize = 52;
/// How long an accepted request's token works.
pub const PROBE_TTL: Duration = Duration::from_secs(120);
/// Echoes per token: a probe sends a few, retries included.
const PROBE_ECHOES: usize = 8;

fn probe_mac(token: &[u8; 16], label: &[u8], nonce: &[u8]) -> [u8; 16] {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, token);
    let mut ctx = ring::hmac::Context::with_key(&key);
    ctx.update(label);
    ctx.update(nonce);
    ctx.sign().as_ref()[..16].try_into().unwrap()
}

fn probe_id(token: &[u8; 16]) -> [u8; 8] {
    probe_mac(token, b"noise-reach id", &[])[..8].try_into().unwrap()
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn probe_frame(magic: &[u8; 12], token: &[u8; 16], label: &[u8], nonce: &[u8; 16]) -> [u8; PROBE_LEN] {
    let mut out = [0u8; PROBE_LEN];
    out[..12].copy_from_slice(magic);
    out[12..20].copy_from_slice(&probe_id(token));
    out[20..36].copy_from_slice(nonce);
    out[36..].copy_from_slice(&probe_mac(token, label, nonce));
    out
}

/// The probe datagram for `token` with a fresh `nonce` (the app's side).
pub fn probe_datagram(token: &[u8; 16], nonce: &[u8; 16]) -> [u8; PROBE_LEN] {
    probe_frame(PROBE_MAGIC, token, b"noise-reach probe", nonce)
}

/// The host's reply to [`probe_datagram`]`(token, nonce)`.
pub fn probe_reply(token: &[u8; 16], nonce: &[u8; 16]) -> [u8; PROBE_LEN] {
    probe_frame(PROBE_REPLY, token, b"noise-reach reply", nonce)
}

/// What the host itself observed for one request. Each leg records the
/// vantage (inside or outside private ranges) of the address it came from;
/// the address itself is never kept.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProbeSeen {
    /// The native probe reached the host's endpoint (first success only).
    pub native: Option<&'static str>,
    /// A WebRTC-port probe proving the token reached the gateway, which
    /// answered it.
    pub webrtc: Option<&'static str>,
}

impl ProbeSeen {
    /// The report's summary vantage: the native leg's, else the WebRTC
    /// leg's; `unknown` only when the host saw neither.
    pub fn vantage(&self) -> &'static str {
        self.native.or(self.webrtc).unwrap_or("unknown")
    }
}

/// One transport as the member's app reports it (`report_reachability`).
#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientLeg {
    pub ok: bool,
    /// The app did not send this probe (its target failed a safety check,
    /// or the server had no valid endpoint for it).
    #[serde(default)]
    pub skipped: bool,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub cert_not_after_ms: Option<i64>,
    /// The HTTPS leg: the origin the app tested.
    #[serde(default)]
    pub origin: Option<String>,
}

/// A detail from the app: control characters dropped, at most 120 chars.
pub fn clean_detail(detail: Option<String>) -> Option<String> {
    detail
        .map(|d| d.chars().filter(|c| !c.is_control()).take(120).collect::<String>())
        .filter(|d| !d.trim().is_empty())
}

/// One transport's stored result. A pass needs both halves: the host saw
/// the probe (`observed`, with the vantage of its source) and the app got
/// the host's reply (`client.ok`). Anything less keeps the app's detail.
pub fn leg(client: Option<ClientLeg>, observed: Option<&'static str>) -> Value {
    let skipped = client.as_ref().is_none_or(|c| c.skipped);
    let confirmed = client.as_ref().is_some_and(|c| c.ok && !c.skipped);
    let detail = client.and_then(|c| clean_detail(c.detail));
    match observed {
        _ if skipped => json!({"ok": false, "untested": true,
            "detail": detail.unwrap_or_else(|| "not tested by the app".into())}),
        Some(vantage) if confirmed => json!({"ok": true, "vantage": vantage}),
        Some(vantage) => json!({"ok": false, "vantage": vantage,
            "detail": detail.unwrap_or_else(|| "the server received the test, but its reply did not reach the app".into())}),
        None if confirmed => json!({"ok": false,
            "detail": "the app reported a reply, but this server never received the test"}),
        None => json!({"ok": false, "detail": detail.unwrap_or_else(|| "no reply".into())}),
    }
}

struct Token {
    request: i64,
    /// What we asked the member to test, even if DNS changes mid-probe.
    webrtc: Option<SocketAddr>,
    expires: Instant,
    seen: ProbeSeen,
    native_done: bool,
    /// Nonces of the WebRTC probes answered: a replayed datagram is
    /// dropped, and their number bounds the echoes.
    nonces: Vec<[u8; 16]>,
}

/// Tokens of accepted reachability requests, shared by the request handler
/// and the WebRTC gateway. Only unmatched datagrams of exactly
/// [`PROBE_LEN`] bytes on the WebRTC port ever look here; media never does.
#[derive(Default)]
pub struct ProbeTokens {
    tokens: Mutex<HashMap<[u8; 16], Token>>,
}

impl std::fmt::Debug for ProbeTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print tokens.
        f.write_str("ProbeTokens")
    }
}

impl ProbeTokens {
    pub fn issue(&self, request: i64) -> Result<[u8; 16]> {
        self.issue_for_endpoint(request, None)
    }

    pub(crate) fn issue_for_endpoint(
        &self,
        request: i64,
        webrtc: Option<SocketAddr>,
    ) -> Result<[u8; 16]> {
        let token: [u8; 16] = ring::rand::generate(&ring::rand::SystemRandom::new())
            .map_err(|_| anyhow::anyhow!("generating a probe token"))?
            .expose();
        let now = Instant::now();
        let mut tokens = self.tokens.lock().unwrap();
        tokens.retain(|_, t| t.expires > now && t.request != request);
        tokens.insert(
            token,
            Token {
                request,
                webrtc,
                expires: now + PROBE_TTL,
                seen: ProbeSeen::default(),
                native_done: false,
                nonces: Vec::new(),
            },
        );
        Ok(token)
    }

    /// A native probe arrived with `token` from the validated address `ip`.
    /// Returns its request. The native leg is consumed by its first success:
    /// a repeat (from anywhere) is refused and the first observation kept.
    pub fn native(&self, token: &[u8; 16], ip: IpAddr) -> Option<i64> {
        let mut tokens = self.tokens.lock().unwrap();
        let entry = tokens.get_mut(token).filter(|t| t.expires > Instant::now())?;
        if entry.native_done {
            return None;
        }
        entry.native_done = true;
        entry.seen.native = Some(vantage(ip));
        Some(entry.request)
    }

    /// A WebRTC-port probe datagram from `source`. When it proves a live
    /// token with a nonce not seen before (and the echo budget is not
    /// spent), records the observation and returns the reply for `source`.
    /// Anything else gets no reply and changes nothing: the gateway never
    /// sends to an address that did not prove the token, and the WebRTC leg
    /// needs nothing from the native one.
    pub fn echo(&self, datagram: &[u8], source: SocketAddr) -> Option<[u8; PROBE_LEN]> {
        if datagram.len() != PROBE_LEN || &datagram[..12] != PROBE_MAGIC {
            return None;
        }
        let (id, nonce, mac) = (&datagram[12..20], &datagram[20..36], &datagram[36..]);
        let nonce: [u8; 16] = nonce.try_into().ok()?;
        let now = Instant::now();
        let mut tokens = self.tokens.lock().unwrap();
        let (token, entry) = tokens
            .iter_mut()
            .find(|(token, t)| t.expires > now && same(&probe_id(token), id))?;
        if !same(&probe_mac(token, b"noise-reach probe", &nonce), mac)
            || entry.nonces.contains(&nonce)
            || entry.nonces.len() >= PROBE_ECHOES
        {
            return None;
        }
        entry.nonces.push(nonce);
        entry.seen.webrtc.get_or_insert(vantage(source.ip()));
        Some(probe_reply(token, &nonce))
    }

    /// What the host saw for `request` so far. The token stays live: forget
    /// it with [`ProbeTokens::remove`] once the report is stored.
    pub fn peek(&self, request: i64) -> ProbeSeen {
        self.peek_with_endpoint(request).0
    }

    pub(crate) fn peek_with_endpoint(&self, request: i64) -> (ProbeSeen, Option<SocketAddr>) {
        let tokens = self.tokens.lock().unwrap();
        tokens
            .values()
            .find(|t| t.request == request)
            .map(|t| (t.seen.clone(), t.webrtc))
            .unwrap_or_default()
    }

    /// Forget `request`'s token, after its report was committed.
    pub fn remove(&self, request: i64) {
        self.tokens.lock().unwrap().retain(|_, t| t.request != request);
    }
}

pub fn hex(bytes: &[u8]) -> String {
    crate::hex_lower(bytes)
}

pub fn unhex16(text: &str) -> Option<[u8; 16]> {
    if text.len() != 32 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
pub(crate) async fn test_serve_ok_and_oversize(
    expected_ua: String,
    expected_accept: Option<&'static str>,
    ok_body: &'static str,
    limit: usize,
) -> (u16, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 2048];
        let n = sock.read(&mut buf).await.unwrap();
        let req = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
        assert!(req.contains(&format!("user-agent: {}", expected_ua.to_ascii_lowercase())), "{req}");
        assert!(req.contains("accept-encoding: identity"), "{req}");
        if let Some(accept) = expected_accept {
            assert!(req.contains(&format!("accept: {}", accept.to_ascii_lowercase())), "{req}");
        }
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ok_body}",
            ok_body.len()
        );
        sock.write_all(resp.as_bytes()).await.unwrap();

        let (mut sock, _) = listener.accept().await.unwrap();
        let _ = sock.read(&mut buf).await.unwrap();
        let oversize = vec![b' '; limit + 1];
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            oversize.len()
        );
        let _ = sock.write_all(head.as_bytes()).await;
        let _ = sock.write_all(&oversize).await;
    });
    (port, handle)
}

#[cfg(test)]
pub(crate) async fn test_serve_stall() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        let (_sock, _) = listener.accept().await.unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
    });
    (port, handle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_history_expires_even_when_idle_and_the_wall_clock_jumps() {
        let metrics = StreamMetrics::default();
        metrics.sample(WatchSample { at_ms: u64::MAX, ..Default::default() });
        let at = metrics.samples.lock().unwrap()[0].0;
        assert_eq!(metrics.recent_at(at + Duration::from_secs(5), 10_000)[0].at_ms, 5_000);
        assert_eq!(metrics.recent_at(at + Duration::from_millis(299_999), 12_345).len(), 1);
        metrics.expire_samples(at + Duration::from_secs(300));
        assert!(metrics.samples.lock().unwrap().is_empty());
    }

    #[test]
    fn relay_history_clamps_concurrent_samples_and_preserves_normal_timestamps() {
        let metrics = StreamMetrics::default();
        let before = Instant::now();
        assert!(metrics.sample(WatchSample { at_ms: 10_010, ..Default::default() }));
        let guard = metrics.samples.lock().unwrap();
        let at = guard[0].0;
        assert!(!metrics.sample(WatchSample::default()));
        drop(guard);
        assert_eq!(metrics.recent_at(before, 10_000)[0].at_ms, 10_000);
        assert_eq!(metrics.recent_at(at + Duration::from_secs(1), 11_011)[0].at_ms, 10_010);
        assert_eq!(metrics.recent_at(at + Duration::from_secs(1), 30_000)[0].at_ms, 29_000);
    }

    #[test]
    fn vantage_classifies_private_and_public_addresses() {
        for inside in ["10.1.2.3", "192.168.1.5", "172.20.0.1", "127.0.0.1", "100.100.1.1", "::1", "fd00::1", "::ffff:192.168.0.2"] {
            assert_eq!(vantage(inside.parse().unwrap()), "inside", "{inside}");
        }
        for outside in ["8.8.8.8", "100.128.0.1", "2001:4860::8888", "::ffff:1.1.1.1"] {
            assert_eq!(vantage(outside.parse().unwrap()), "outside", "{outside}");
        }
    }

    #[test]
    fn probes_remember_the_address_sent_to_each_member() {
        let probes = ProbeTokens::default();
        let old = "203.0.113.1:47991".parse().unwrap();
        let new = "203.0.113.2:47991".parse().unwrap();
        probes.issue_for_endpoint(1, Some(old)).unwrap();
        probes.issue_for_endpoint(2, Some(new)).unwrap();
        assert_eq!(probes.peek_with_endpoint(1).1, Some(old));
        assert_eq!(probes.peek_with_endpoint(2).1, Some(new));
        probes.remove(1);
        assert_eq!(probes.peek_with_endpoint(1).1, None);
    }

    #[test]
    fn probe_echo_needs_a_proof_of_the_token_and_is_bounded() {
        let tokens = ProbeTokens::default();
        let token = tokens.issue(7).unwrap();
        let other = tokens.issue(8).unwrap();
        let app: SocketAddr = "203.0.113.9:50000".parse().unwrap();
        let elsewhere: SocketAddr = "198.51.100.7:50000".parse().unwrap();
        let nonce = |n: u8| [n; 16];
        // The datagram carries no token: only an id and a MAC.
        let probe = probe_datagram(&token, &nonce(1));
        assert!(!probe.windows(16).any(|w| w == token));
        // The WebRTC leg is answered on its own, without the native leg.
        let reply = tokens.echo(&probe, app).expect("a valid proof is answered");
        assert_eq!(reply, probe_reply(&token, &nonce(1)));
        assert_eq!(reply.len(), probe.len(), "never larger than the request");
        assert_eq!(tokens.peek(7), ProbeSeen { native: None, webrtc: Some("outside") });
        // A replay of an answered datagram (from anywhere) gets nothing.
        assert!(tokens.echo(&probe, app).is_none());
        assert!(tokens.echo(&probe, elsewhere).is_none());
        // Without the token, no datagram is answered: a wrong MAC, another
        // token's id with this MAC, a forged token, a short datagram.
        let mut wrong = probe_datagram(&token, &nonce(2));
        wrong[40] ^= 1;
        assert!(tokens.echo(&wrong, elsewhere).is_none());
        let mut mixed = probe_datagram(&token, &nonce(3));
        mixed[12..20].copy_from_slice(&probe_datagram(&other, &nonce(3))[12..20]);
        assert!(tokens.echo(&mixed, elsewhere).is_none());
        assert!(tokens.echo(&probe_datagram(&[9; 16], &nonce(4)), elsewhere).is_none());
        assert!(tokens.echo(&probe_datagram(&token, &nonce(5))[..40], app).is_none());
        assert_eq!(tokens.peek(8), ProbeSeen::default(), "the other request saw nothing");
        // The native leg is consumed by its first success.
        assert_eq!(tokens.native(&token, app.ip()), Some(7));
        assert_eq!(tokens.native(&token, elsewhere.ip()), None);
        assert_eq!(tokens.peek(7).native, Some("outside"));
        // Echoes are bounded per token.
        for n in 6..6 + PROBE_ECHOES as u8 - 1 {
            assert!(tokens.echo(&probe_datagram(&token, &nonce(n)), app).is_some(), "{n}");
        }
        assert!(tokens.echo(&probe_datagram(&token, &nonce(99)), app).is_none(), "echoes are bounded per token");
        // Peeking keeps the token; removing (after the report is stored)
        // forgets it.
        tokens.remove(7);
        assert_eq!(tokens.peek(7), ProbeSeen::default());
        assert!(tokens.echo(&probe_datagram(&token, &nonce(100)), app).is_none(), "removed tokens are gone");
    }

    #[tokio::test]
    async fn health_exchange_enforces_user_agent_body_cap_and_timeout() {
        assert_eq!(EXCHANGE_TIMEOUT, Duration::from_secs(10));
        assert_eq!(FEED_LIMIT, 512 * 1024);

        let (port, server) = test_serve_ok_and_oversize(
            NOISE_USER_AGENT.to_owned(),
            Some("application/vnd.github+json"),
            r#"{"tag_name":"v2.0.0"}"#,
            FEED_LIMIT,
        )
        .await;
        let url = format!("http://127.0.0.1:{port}/releases/latest");
        assert_eq!(fetch_feed(&url).await.unwrap()["tag_name"], "v2.0.0");
        let err = fetch_feed(&url).await.unwrap_err();
        assert!(err.to_string().contains("response too large"), "{err}");
        server.await.unwrap();

        let (stall_port, hold) = test_serve_stall().await;
        let err = exchange_opts(
            &format!("http://127.0.0.1:{stall_port}/slow"),
            ExchangeOpts {
                body: None,
                accept: "application/json",
                user_agent: NOISE_USER_AGENT,
                limit: 1024,
                timeout: Duration::from_millis(80),
                pin: None,
            },
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
        hold.abort();
    }
}
