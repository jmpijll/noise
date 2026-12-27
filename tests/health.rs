//! Owner health page (UX work package 12): the egress history, cgroup
//! parsing, deployment detection and rendered steps, the release feed, the
//! probes a member's Windows app runs, and the host API end to end (owner
//! only, KPI shapes, reachability requests stored with who and when).
//!
//! No external network: every endpoint binds 127.0.0.1. Every wait is bounded.
use std::{
    future::Future,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use noise_relay::{
    accounts,
    health::{self, Bucket, BUCKET_MS, BUCKETS, Deployment, EgressHistory},
    identity, product, transport,
};
use quinn::{Connection, Endpoint};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{task::JoinHandle, time::timeout};

const WAIT: Duration = Duration::from_secs(10);
const TEST_LIMIT: Duration = Duration::from_secs(120);

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/cgroup")
        .join(name)
}

// ---------------------------------------------------------------------------
// Egress history
// ---------------------------------------------------------------------------

const T0: i64 = 1_765_000_000_000 - 1_765_000_000_000 % BUCKET_MS;

#[test]
fn egress_buckets_roll_over_by_wall_clock_number() {
    let mut h = EgressHistory::new();
    // 10 s samples of 1,250,000 bytes: 1000 kbps.
    assert_eq!(h.record(T0 + 1_000, 1_250_000, 10_000), None);
    assert_eq!(h.record(T0 + 11_000, 1_250_000, 10_000), None);
    let current = h.current().unwrap();
    assert_eq!(current.index, T0 / BUCKET_MS);
    assert_eq!(current.bytes, 2_500_000);
    assert_eq!(current.covered_ms, 20_000);
    assert_eq!(current.kbps(), Some(1000));
    // The first sample of the next bucket hands back the finished one.
    let finished = h.record(T0 + BUCKET_MS + 5, 0, 10_000).expect("rollover");
    assert_eq!(finished.index, T0 / BUCKET_MS);
    assert_eq!(finished.bytes, 2_500_000);
    // A wall clock stepping back keeps adding to the newest bucket.
    assert_eq!(h.record(T0 + 2_000, 125_000, 10_000), None);
    assert_eq!(h.current().unwrap().index, T0 / BUCKET_MS + 1);
    assert_eq!(h.current().unwrap().bytes, 125_000);
    // Covered time never exceeds the bucket.
    h.record(T0 + BUCKET_MS + 6, 0, BUCKET_MS as u64 * 3);
    assert_eq!(h.current().unwrap().covered_ms, BUCKET_MS as u64);
}

#[test]
fn egress_series_is_24_hours_with_gaps_and_a_wrapping_ring() {
    let mut h = EgressHistory::new();
    h.record(T0 + 1, 1_250_000, 10_000); // 1000 kbps at bucket 0
    h.record(T0 + 3 * BUCKET_MS + 1, 2_500_000, 10_000); // 2000 kbps at bucket 3
    let now = T0 + 3 * BUCKET_MS + 60_000;
    let series = h.series(now);
    assert_eq!(series.len(), BUCKETS);
    assert_eq!(series.last().unwrap().start_ms, T0 + 3 * BUCKET_MS);
    assert_eq!(series[BUCKETS - 1].kbps, Some(2000));
    assert_eq!(series[BUCKETS - 2].kbps, None, "no sample: a gap, not zero");
    assert_eq!(series[BUCKETS - 4].kbps, Some(1000));
    let peak = h.peak(now).unwrap();
    assert_eq!((peak.start_ms, peak.kbps), (T0 + 3 * BUCKET_MS, Some(2000)));
    // A day later the ring has wrapped: the slot of bucket 0 is reused by
    // bucket 96 and the old figure no longer shows anywhere.
    let later = T0 + BUCKETS as i64 * BUCKET_MS + 1;
    h.record(later, 125_000, 10_000);
    let series = h.series(later);
    assert_eq!(series.len(), BUCKETS);
    assert_eq!(series.first().unwrap().start_ms, T0 + BUCKET_MS);
    assert_eq!(series.last().unwrap().kbps, Some(100));
    assert_eq!(series.iter().filter(|p| p.kbps.is_some()).count(), 2);
    assert_eq!(h.get(T0 / BUCKET_MS), None);
    // Saved rows: only the window.
    let rows = h.rows(later);
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|b| b.index > later / BUCKET_MS - BUCKETS as i64));
}

#[test]
fn egress_history_restores_saved_buckets_inside_the_window() {
    let now = T0 + 10 * BUCKET_MS + 1;
    let mut h = EgressHistory::new();
    h.restore(
        [
            Bucket { index: T0 / BUCKET_MS + 9, bytes: 1_000, covered_ms: 1_000 },
            // Too old and in the future: ignored.
            Bucket { index: T0 / BUCKET_MS - 200, bytes: 9, covered_ms: 9 },
            Bucket { index: T0 / BUCKET_MS + 50, bytes: 9, covered_ms: 9 },
        ],
        now,
    );
    assert_eq!(h.get(T0 / BUCKET_MS + 9).unwrap().kbps(), Some(8));
    assert_eq!(h.series(now).iter().filter(|p| p.kbps.is_some()).count(), 1);
    // A restart inside the current bucket keeps what was saved of it.
    h.restore([Bucket { index: T0 / BUCKET_MS + 10, bytes: 500, covered_ms: 500 }], now);
    h.record(now + 10, 500, 500);
    assert_eq!(h.current().unwrap().bytes, 1_000);
    assert_eq!(h.current().unwrap().covered_ms, 1_000);
}

#[test]
fn a_finished_bucket_stays_dirty_until_a_save_succeeds() {
    let mut h = EgressHistory::new();
    let first = T0 + 14 * 60_000;
    h.record(first, 1_000, 10_000);
    let pending = h.pending(first);
    assert_eq!(pending.len(), 1, "the current bucket waits for its save");
    h.mark_saved(&pending);
    assert!(h.pending(first).is_empty());
    h.record(first + 10_000, 500, 10_000);
    // The rollover save fails (a busy host): nothing is marked saved, and
    // the finished bucket stays pending next to the new current one.
    let rolled = T0 + BUCKET_MS + 5_000;
    assert!(h.record(rolled, 200, 10_000).is_some());
    let after_rollover = h.pending(rolled);
    assert_eq!(after_rollover.iter().map(|b| b.bytes).collect::<Vec<_>>(), [1_500, 200]);
    assert!(h.behind(rolled), "a finished bucket is behind: retry on the next tick");
    // Later ticks still carry it, with the current bucket's newer figures.
    let later = rolled + 10_000;
    h.record(later, 300, 10_000);
    let retry = h.pending(later);
    assert_eq!(retry.iter().map(|b| b.bytes).collect::<Vec<_>>(), [1_500, 500]);
    // The retry commits: both are clean until the current one grows again.
    h.mark_saved(&retry);
    assert!(h.pending(later).is_empty() && !h.behind(later));
    h.record(later + 10_000, 1, 10_000);
    assert_eq!(h.pending(later + 10_000).iter().map(|b| b.bytes).collect::<Vec<_>>(), [501]);
    // A save of figures that grew meanwhile leaves the bucket dirty.
    let stale = h.pending(later + 10_000);
    h.record(later + 20_000, 9, 10_000);
    h.mark_saved(&stale);
    assert_eq!(h.pending(later + 20_000).iter().map(|b| b.bytes).collect::<Vec<_>>(), [510]);
    // Buckets restored from the database are clean.
    let mut restored = EgressHistory::new();
    restored.restore(retry.clone(), later);
    assert!(restored.pending(later).is_empty());
}

#[test]
fn egress_buckets_survive_the_database() {
    let temp = tempfile::tempdir().unwrap();
    let db = rusqlite::Connection::open(temp.path().join("h.sqlite3")).unwrap();
    accounts::schema(&db).unwrap();
    health::schema(&db).unwrap();
    let now = T0 + 5 * BUCKET_MS;
    let old = Bucket { index: now / BUCKET_MS - BUCKETS as i64 - 1, bytes: 1, covered_ms: 1 };
    let kept = Bucket { index: now / BUCKET_MS - 1, bytes: 10, covered_ms: 20 };
    health::save_buckets(&db, &[old, kept], now).unwrap();
    // Saving again replaces the figures of a bucket.
    let kept2 = Bucket { bytes: 30, ..kept };
    health::save_buckets(&db, &[kept2], now).unwrap();
    assert_eq!(health::load_buckets(&db, now).unwrap(), vec![kept2]);
}

#[test]
fn egress_meter_adds_without_locks() {
    let meter = Arc::new(health::EgressMeter::default());
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let meter = meter.clone();
            std::thread::spawn(move || (0..1000).for_each(|_| meter.add(1200)))
        })
        .collect();
    threads.into_iter().for_each(|t| t.join().unwrap());
    assert_eq!(meter.total(), 4 * 1000 * 1200);
}

// ---------------------------------------------------------------------------
// cgroup and volume
// ---------------------------------------------------------------------------

#[test]
fn cgroup_v2_in_a_namespace_reads_the_mount_root() {
    let sample = health::read_cgroup(&fixture("v2"), "0::/\n").unwrap();
    assert_eq!(sample.version, 2);
    assert_eq!(sample.cpu_usage_usec, Some(5_000_000));
    assert_eq!(sample.cpu_limit_cores, Some(2.0));
    // memory.current minus inactive_file, as docker stats reports it.
    assert_eq!(sample.memory_bytes, Some(268_435_456 - 46_137_344));
    assert_eq!(sample.memory_limit_bytes, None, "memory.max is 'max'");
    // An outer path that does not exist inside the namespace falls back to
    // the root.
    let outer = health::read_cgroup(&fixture("v2"), "0::/docker/0123abcd\n").unwrap();
    assert_eq!(outer, sample);
}

#[test]
fn cgroup_v2_without_a_namespace_reads_the_nested_group() {
    let sample = health::read_cgroup(&fixture("v2-nested"), "0::/system.slice/noise.service\n").unwrap();
    assert_eq!(sample.cpu_usage_usec, Some(42));
    assert_eq!(sample.cpu_limit_cores, None, "cpu.max 'max' is no limit");
    assert_eq!(sample.memory_bytes, Some(1_048_576));
    assert_eq!(sample.memory_limit_bytes, Some(2_147_483_648));
}

#[test]
fn cgroup_v1_reads_cpuacct_and_memory_controllers() {
    let proc = "12:memory:/docker/abc\n11:cpu,cpuacct:/docker/abc\n1:name=systemd:/docker/abc\n";
    let sample = health::read_cgroup(&fixture("v1"), proc).unwrap();
    assert_eq!(sample.version, 1);
    assert_eq!(sample.cpu_usage_usec, Some(7_000_000), "nanoseconds to microseconds");
    assert_eq!(sample.cpu_limit_cores, Some(0.5));
    assert_eq!(sample.memory_bytes, Some(536_870_912 - 134_217_728));
    assert_eq!(sample.memory_limit_bytes, Some(1_073_741_824));
    let unlimited = health::read_cgroup(&fixture("v1-unlimited"), "4:memory:/\n3:cpu,cpuacct:/\n").unwrap();
    assert_eq!(unlimited.cpu_limit_cores, None, "a -1 quota is no limit");
    assert_eq!(unlimited.memory_limit_bytes, None, "the page-counter maximum is no limit");
    assert_eq!(unlimited.memory_bytes, Some(4096));
}

#[test]
fn cgroup_v1_with_cpu_and_cpuacct_mounted_apart_keeps_the_quota() {
    // Some hosts mount the controllers separately: the quota lives under
    // cpu/, the usage under cpuacct/.
    let proc = "5:memory:/docker/abc
4:cpuacct:/docker/abc
3:cpu:/docker/abc
";
    let sample = health::read_cgroup(&fixture("v1-split"), proc).unwrap();
    assert_eq!(sample.cpu_limit_cores, Some(1.5));
    assert_eq!(sample.cpu_usage_usec, Some(7_000_000));
    assert_eq!(sample.memory_bytes, Some(104_857_600));
    assert_eq!(sample.memory_limit_bytes, Some(536_870_912));
}

#[test]
fn no_cgroup_reads_as_unknown() {
    assert_eq!(health::read_cgroup(&fixture("missing"), "0::/\n"), None);
    assert_eq!(health::read_cgroup(&fixture("v2"), ""), None);
}

#[test]
fn cpu_percent_uses_the_limit_or_the_cores() {
    let before = health::CgroupSample { version: 2, cpu_usage_usec: Some(1_000_000), ..Default::default() };
    let after = health::CgroupSample { cpu_usage_usec: Some(1_500_000), ..before.clone() };
    // 0.5 s of CPU in 10 s on 4 cores: 1.25 %.
    let p = health::cpu_percent(&before, &after, Duration::from_secs(10), 4.0).unwrap();
    assert!((p - 1.25).abs() < 1e-9, "{p}");
    let limited = health::CgroupSample { cpu_limit_cores: Some(0.5), ..after.clone() };
    let p = health::cpu_percent(&before, &limited, Duration::from_secs(10), 4.0).unwrap();
    assert!((p - 10.0).abs() < 1e-9, "{p}");
    let unknown = health::CgroupSample { cpu_usage_usec: None, ..after };
    assert_eq!(health::cpu_percent(&before, &unknown, Duration::from_secs(10), 4.0), None);
}

#[test]
fn volume_stat_counts_the_state_directory_and_probes_writes() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("noise.sqlite3"), vec![0u8; 4096]).unwrap();
    std::fs::create_dir(temp.path().join("client")).unwrap();
    std::fs::write(temp.path().join("client").join("cert.der"), vec![0u8; 100]).unwrap();
    let stat = health::volume_stat(temp.path());
    assert_eq!(stat.data_bytes, 4196);
    assert!(stat.writable);
    assert!(stat.last_write_ms.is_some());
    // The write probe leaves nothing behind.
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 2);
    assert_eq!(cfg!(unix), stat.free_bytes.is_some());
}

// ---------------------------------------------------------------------------
// Deployment, steps and the release feed
// ---------------------------------------------------------------------------

#[test]
fn deployment_detection() {
    assert_eq!(health::parse_deployment(None), Deployment::Unknown { invalid: false });
    assert_eq!(health::parse_deployment(Some("  ")), Deployment::Unknown { invalid: false });
    assert_eq!(
        health::parse_deployment(Some("compose:server:../host.env")),
        Deployment::Compose { service: "server".into(), env_file: Some("../host.env".into()) }
    );
    assert_eq!(
        health::parse_deployment(Some("compose:noise")),
        Deployment::Compose { service: "noise".into(), env_file: None }
    );
    assert_eq!(
        health::parse_deployment(Some("compose")),
        Deployment::Compose { service: "server".into(), env_file: None }
    );
    assert_eq!(
        health::parse_deployment(Some("docker:noise-dev")),
        Deployment::Docker { container: Some("noise-dev".into()), volume: None }
    );
    assert_eq!(
        health::parse_deployment(Some("docker:noise-dev:noise-dev-state")),
        Deployment::Docker {
            container: Some("noise-dev".into()),
            volume: Some("noise-dev-state".into()),
        }
    );
    assert_eq!(
        health::parse_deployment(Some("docker:noise-dev:/srv/noise data")),
        Deployment::Docker {
            container: Some("noise-dev".into()),
            volume: Some("/srv/noise data".into()),
        }
    );
    // Env-file paths may hold spaces and quotes (every value is quoted);
    // control characters and unsafe service or container names are refused.
    assert_eq!(
        health::parse_deployment(Some("compose:server:../my host's.env")),
        Deployment::Compose { service: "server".into(), env_file: Some("../my host's.env".into()) }
    );
    for bad in ["compose:server:a	b", "compose:a;b", "docker:x y", "docker:noise-dev:bad:vol", "kubernetes", "compose:$(reboot)"] {
        assert_eq!(health::parse_deployment(Some(bad)), Deployment::Unknown { invalid: true }, "{bad}");
    }
    assert_eq!(health::parse_data_volume(Some("noise-dev-state")).as_deref(), Some("noise-dev-state"));
    assert_eq!(health::parse_data_volume(Some("bad:vol")), None);
    assert_eq!(health::parse_image_ref(Some("ghcr.io/jmpijll/noise:1.4.4")).as_deref(), Some("ghcr.io/jmpijll/noise:1.4.4"));
    assert_eq!(health::parse_image_ref(Some("noise:dev; rm -rf /")), None);
    assert_eq!(health::parse_image_ref(None), None);
}

#[test]
fn proxy_stack_preserves_both_files_in_every_update_and_rollback_step() {
    let dep = Deployment::ComposeProxy { service: "server".into(), env_file: Some("../host.env".into()) };
    let steps = health::render_steps(&dep, Some("ghcr.io/jmpijll/noise:1.4.4"), "1.4.4", Some("1.4.5"), Path::new("/data/identity"));
    let dc = "docker compose --env-file '../host.env' -f compose.yaml -f compose.proxy.yaml";
    for command in [&steps.pin, &steps.stop, &steps.backup, &steps.update, &steps.recovery] {
        assert!(command.contains(dc));
        assert_eq!(command.matches("docker compose").count(), command.matches(dc).count());
    }
}

#[test]
fn compose_steps_pin_the_running_image_and_recover_without_pulling() {
    let dep = health::parse_deployment(Some("compose:server:../host.env"));
    let steps = health::render_steps(&dep, Some("ghcr.io/jmpijll/noise:1.4.4"), "1.4.4", Some("1.4.5"), Path::new("/data/identity"));
    assert!(!steps.generic && !steps.template);
    let dc = "docker compose --env-file '../host.env'";
    assert_eq!(steps.pin, format!("docker tag \"$(docker inspect -f '{{{{.Image}}}}' \"$({dc} ps -aq 'server')\")\" noise:rollback"));
    assert_eq!(steps.stop, format!("{dc} stop 'server'"));
    assert_eq!(
        steps.backup,
        format!("docker run --rm --volumes-from \"$({dc} ps -aq 'server')\" -v \"$PWD:/backup\" busybox tar czf '/backup/noise-data-1.4.4.tgz' -C '/data' --exclude 'identity/.noise-new' --exclude 'identity/.noise-unclaimed' --exclude 'identity/host.lock' --exclude 'identity/admin.port' --exclude 'identity/launcher.lock' --exclude 'identity/host.log' --exclude 'identity/.pre-restore-*' --exclude 'identity/.restore-*' --exclude 'identity/.health-probe*' --exclude 'identity/client/.restore-write-probe-*' 'identity'")
    );
    assert_eq!(steps.set_image, "Set NOISE_IMAGE=ghcr.io/jmpijll/noise:1.4.5 in ../host.env.");
    assert_eq!(steps.update, format!("{dc} up -d --pull always 'server'"));
    // Recovery: check the backup while the server runs, stop, restore with
    // the pinned image's `noise-server restore`, start it and wait until it
    // is healthy (tests/health_recovery.rs runs these).
    let r = &steps.recovery;
    let at = |s: &str| r.find(s).unwrap_or_else(|| panic!("missing {s} in {r}"));
    assert!(at("restore '/data/identity' '/backup/noise-data-1.4.4.tgz' --check") < at(&format!("&& {dc} stop 'server'")));
    assert!(at("stop 'server'") < at("restore '/data/identity' '/backup/noise-data-1.4.4.tgz' \\"));
    assert!(at("'/backup/noise-data-1.4.4.tgz' \\") < at(&format!("&& NOISE_IMAGE=noise:rollback {dc} up -d --wait --pull never --no-build 'server'")));
    assert!(!r.contains("busybox") && !r.contains("rm -rf"), "the restore is noise-server's, which never deletes the live data");
    assert!(!r.contains("--undo") && !r.contains("--discard"), "undo and discard are removed");
    assert!(r.contains("back to 1.4.4 (ghcr.io/jmpijll/noise:1.4.4)"));
    let ids: Vec<_> = steps.recovery_steps.iter().map(|s| (s.id, s.optional)).collect();
    assert_eq!(ids, [("recover", false)]);
}

#[test]
fn steps_without_an_env_file_or_a_deployment() {
    let dep = health::parse_deployment(Some("compose:server"));
    let steps = health::render_steps(&dep, None, "1.4.4", Some("1.4.5"), Path::new("/data/identity"));
    assert_eq!(steps.update, "docker compose up -d --pull always 'server'");
    assert!(steps.recovery.contains("docker compose stop 'server'"));
    assert!(!steps.recovery.contains("--env-file"));
    assert_eq!(steps.set_image, "Set NOISE_IMAGE=<the 1.4.5 image> in .env next to compose.yaml.");
    let generic = health::render_steps(&Deployment::Unknown { invalid: false }, None, "1.4.4", None, Path::new("/data/identity"));
    assert!(generic.generic && generic.template);
    assert_eq!(generic.pin, "docker tag \"$(docker inspect -f '{{.Image}}' <container>)\" noise:rollback");
    assert_eq!(generic.stop, "docker stop <container>");
    assert!(generic.recovery.contains("container=$1; shift"));
    assert!(!generic.recovery.contains("--volumes-from"));
    let docker = health::render_steps(&Deployment::Docker { container: Some("noise-dev".into()), volume: Some("noise-dev-state".into()) }, None, "1.4.4", None, Path::new("/data/identity"));
    assert!(!docker.generic && docker.template);
    assert_eq!(docker.stop, "docker stop 'noise-dev'");
    assert_eq!(docker.update, "docker rm 'noise-dev' && docker run -d --name 'noise-dev' <the options it was started with> <the new image>");
    assert!(docker.backup.contains("-v 'noise-dev-state:/data'") && !docker.backup.contains("--volumes-from"));
    assert!(docker.backup.ends_with("-C '/data' --exclude 'identity/.noise-new' --exclude 'identity/.noise-unclaimed' --exclude 'identity/host.lock' --exclude 'identity/admin.port' --exclude 'identity/launcher.lock' --exclude 'identity/host.log' --exclude 'identity/.pre-restore-*' --exclude 'identity/.restore-*' --exclude 'identity/.health-probe*' --exclude 'identity/client/.restore-write-probe-*' 'identity'"));
    assert!(docker.recovery.contains("data_volume='noise-dev-state'") && !docker.recovery.contains("--volumes-from"));
    // A state directory that is not a container path gets a placeholder,
    // never a silent /data/identity.
    let native = health::render_steps(&Deployment::Docker { container: Some("noise-dev".into()), volume: None }, None, "1.4.4", None, Path::new("C:/state"));
    assert!(native.state_placeholder && !native.generic && native.backup.ends_with("-C '<its parent folder>' --exclude '<its name>/.noise-new' --exclude '<its name>/.noise-unclaimed' --exclude '<its name>/host.lock' --exclude '<its name>/admin.port' --exclude '<its name>/launcher.lock' --exclude '<its name>/host.log' --exclude '<its name>/.pre-restore-*' --exclude '<its name>/.restore-*' --exclude '<its name>/.health-probe*' --exclude '<its name>/client/.restore-write-probe-*' '<its name>'"));
}

#[test]
fn recovery_targets_checkpoint_version_and_selects_restart_or_restore_by_schema() {
    let compose = health::parse_deployment(Some("compose:server:../host.env"));
    let docker = Deployment::Docker { container: Some("noise-dev".into()), volume: Some("noise-dev-state".into()) };

    // 1. Same schema (checkpoint 1.4.3 at schema 1 while 1.4.4 runs at schema 1):
    //    "restart" flow ("Roll back") with NO restore step, targeting 1.4.3 / …:1.4.3.
    let cp_same = health::CheckpointMeta {
        version: "1.4.3",
        image_ref: Some("ghcr.io/jmpijll/noise:1.4.3"),
        schema_version: Some(1),
    };
    for dep in [&compose, &docker] {
        let (steps, plan) = health::render_steps_for(
            dep,
            Some("ghcr.io/jmpijll/noise:1.4.4"),
            "1.4.4",
            Some("1.4.5"),
            Path::new("/data/identity"),
            1,
            Some(cp_same.clone()),
        );
        assert_eq!(plan.kind, health::RecoveryKind::Restart);
        assert_eq!(plan.label, "Roll back");
        assert_eq!(plan.target_version, "1.4.3");
        assert_eq!(plan.target_image.as_deref(), Some("ghcr.io/jmpijll/noise:1.4.3"));
        assert_eq!(plan.backup_file, "noise-data-1.4.3.tgz");
        assert_eq!(plan.schema_version, 1);
        assert_eq!(plan.checkpoint_schema_version, Some(1));
        assert!(plan.reason.contains("schema 1") && plan.reason.contains("1.4.3"), "{}", plan.reason);
        // Recovery targets 1.4.3, NEVER 1.4.4, and contains no restore command.
        assert!(steps.recovery.contains("back to 1.4.3 (ghcr.io/jmpijll/noise:1.4.3)"), "{}", steps.recovery);
        assert!(!steps.recovery.contains("back to 1.4.4"), "{}", steps.recovery);
        assert!(!steps.recovery.contains("noise-data-1.4.4.tgz"), "{}", steps.recovery);
        assert!(!steps.recovery.contains("restore '") && !steps.recovery.contains("restore \"/backup"), "{}", steps.recovery);
        assert_eq!(steps.recovery, plan.text);
        assert_eq!(steps.recovery_steps, plan.steps);
        // Copied recovery covers BOTH outcomes via `--if-schema-newer-than 1`.
        assert_eq!(plan.copy_kind, health::CopyRecoveryKind::Conditional);
        assert!(plan.copy_text.contains("--if-schema-newer-than"), "{}", plan.copy_text);
        assert!(plan.copy_text.contains("noise-data-1.4.3.tgz"), "{}", plan.copy_text);
        assert!(!plan.copy_text.contains("noise-data-1.4.4.tgz"), "{}", plan.copy_text);
        assert!(!plan.copy_steps.is_empty());
        // Pre-upgrade backup command for the NEXT upgrade still backs up the running 1.4.4.
        assert!(steps.backup.contains("/backup/noise-data-1.4.4.tgz"), "{}", steps.backup);
    }

    // 2. Changed schema (checkpoint 1.4.3 at schema 1 while 1.4.4 runs at schema 2):
    //    "restore" flow ("Roll back and restore data") targeting 1.4.3's backup and image.
    //    Also test deriving target_image from running image_ref when checkpoint.image_ref is None.
    let cp_upgraded = health::CheckpointMeta {
        version: "1.4.3",
        image_ref: None,
        schema_version: Some(1),
    };
    for dep in [&compose, &docker] {
        let (steps, plan) = health::render_steps_for(
            dep,
            Some("ghcr.io/jmpijll/noise:1.4.4"),
            "1.4.4",
            None,
            Path::new("/data/identity"),
            2,
            Some(cp_upgraded.clone()),
        );
        assert_eq!(plan.kind, health::RecoveryKind::Restore);
        assert_eq!(plan.label, "Roll back and restore data");
        assert_eq!(plan.target_version, "1.4.3");
        assert_eq!(plan.target_image.as_deref(), Some("ghcr.io/jmpijll/noise:1.4.3"));
        assert_eq!(plan.backup_file, "noise-data-1.4.3.tgz");
        assert_eq!(plan.schema_version, 2);
        assert_eq!(plan.checkpoint_schema_version, Some(1));
        assert!(plan.reason.contains("schema 2") && plan.reason.contains("schema 1"), "{}", plan.reason);
        assert!(steps.recovery.contains("back to 1.4.3 (ghcr.io/jmpijll/noise:1.4.3)"), "{}", steps.recovery);
        assert!(steps.recovery.contains("noise-data-1.4.3.tgz"), "{}", steps.recovery);
        assert!(!steps.recovery.contains("back to 1.4.4"), "{}", steps.recovery);
        assert!(!steps.recovery.contains("noise-data-1.4.4.tgz"), "{}", steps.recovery);
        assert_eq!(plan.copy_kind, health::CopyRecoveryKind::Conditional);
        assert!(plan.copy_text.contains("--if-schema-newer-than"), "{}", plan.copy_text);
        assert!(plan.copy_text.contains("noise-data-1.4.3.tgz"), "{}", plan.copy_text);
    }

    // 3. Old checkpoint without a schema version (schema_version: None):
    //    defaults to "restore" as the safe choice for both live and copied recovery.
    let cp_legacy = health::CheckpointMeta {
        version: "1.4.3",
        image_ref: Some("ghcr.io/jmpijll/noise:1.4.3"),
        schema_version: None,
    };
    let (steps, plan) = health::render_steps_for(
        &compose,
        Some("ghcr.io/jmpijll/noise:1.4.4"),
        "1.4.4",
        None,
        Path::new("/data/identity"),
        1,
        Some(cp_legacy),
    );
    assert_eq!(plan.kind, health::RecoveryKind::Restore);
    assert_eq!(plan.copy_kind, health::CopyRecoveryKind::Restore);
    assert_eq!(plan.copy_text, plan.text);
    assert_eq!(plan.copy_steps, plan.steps);
    assert!(!plan.copy_text.contains("--if-schema-newer-than"), "{}", plan.copy_text);
    assert_eq!(plan.checkpoint_schema_version, None);
    assert!(plan.reason.contains("no recorded schema version") && plan.reason.contains("safe choice"), "{}", plan.reason);
    assert!(steps.recovery.contains("noise-data-1.4.3.tgz"), "{}", steps.recovery);
    assert!(!steps.recovery.contains("noise-data-1.4.4.tgz"), "{}", steps.recovery);
}

#[test]
fn checkpoint_refreshable_flags_legacy_and_older_checkpoints() {
    // Same release, matching schema: up to date, not refreshable.
    assert_eq!(health::checkpoint_refreshable("1.4.4", 1, "1.4.4", Some(1)), (false, None));
    // Same release, legacy NULL schema_version: refreshable!
    let (refresh, reason) = health::checkpoint_refreshable("1.4.4", 1, "1.4.4", None);
    assert!(refresh);
    assert!(reason.as_deref().unwrap().contains("without a data schema version"), "{reason:?}");
    // Older release with known schema: refreshable.
    let (refresh, reason) = health::checkpoint_refreshable("1.4.4", 1, "1.4.3", Some(1));
    assert!(refresh);
    assert!(reason.as_deref().unwrap().contains("1.4.3") && reason.as_deref().unwrap().contains("1.4.4"), "{reason:?}");
    // Older release with NULL schema: refreshable.
    let (refresh, reason) = health::checkpoint_refreshable("1.4.4", 1, "1.4.3", None);
    assert!(refresh);
    assert!(reason.as_deref().unwrap().contains("without a data schema version"), "{reason:?}");
    // Same release, schema changed: refreshable.
    let (refresh, reason) = health::checkpoint_refreshable("1.4.4", 2, "1.4.4", Some(1));
    assert!(refresh);
    assert!(reason.as_deref().unwrap().contains("schema 1") && reason.as_deref().unwrap().contains("current schema is 2"), "{reason:?}");
}

#[test]
fn image_for_a_new_version_needs_a_version_tag() {
    assert_eq!(health::image_for(Some("ghcr.io/jmpijll/noise:1.4.4"), "1.4.5").as_deref(), Some("ghcr.io/jmpijll/noise:1.4.5"));
    assert_eq!(health::image_for(Some("registry:5000/noise:v1.4.4"), "1.4.5").as_deref(), Some("registry:5000/noise:1.4.5"));
    assert_eq!(health::image_for(Some("noise:dev"), "1.4.5"), None);
    assert_eq!(health::image_for(Some("registry:5000/noise"), "1.4.5"), None);
    assert_eq!(health::image_for(Some("noise@sha256:abc"), "1.4.5"), None);
}

#[test]
fn release_feed_parsing_and_comparison() {
    let release = health::parse_release(&json!({"tag_name": "v1.4.5", "html_url": "https://github.com/jmpijll/noise/releases/tag/v1.4.5", "published_at": "2026-12-01T10:00:00Z"})).unwrap();
    assert_eq!(release.version, "1.4.5");
    assert_eq!(release.url.as_deref(), Some("https://github.com/jmpijll/noise/releases/tag/v1.4.5"));
    assert!(health::parse_release(&json!({"tag_name": "nightly"})).is_none());
    assert!(health::parse_release(&json!({"tag_name": "1.5.0", "prerelease": true})).is_none());
    let foreign = health::parse_release(&json!({"tag_name": "1.5.0", "html_url": "https://evil.example/x"})).unwrap();
    assert_eq!(foreign.url, None, "only GitHub release links are passed on");
    assert!(health::newer("1.4.10", "1.4.9"));
    assert!(!health::newer("1.4.4", "1.4.4"));
    assert!(!health::newer("1.3.9", "1.4.4"));
}

#[tokio::test]
async fn release_feed_is_fetched_over_http_only_on_loopback() -> Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut socket, _) = listener.accept().await?;
        let mut head = vec![0u8; 4096];
        let n = socket.read(&mut head).await?;
        let request = String::from_utf8_lossy(&head[..n]).to_string();
        let body = r#"{"tag_name":"v9.9.9","html_url":"https://github.com/jmpijll/noise/releases/tag/v9.9.9"}"#;
        socket
            .write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes())
            .await?;
        Ok::<_, anyhow::Error>(request)
    });
    let feed = health::fetch_feed(&format!("http://127.0.0.1:{}/releases/latest", addr.port())).await?;
    assert_eq!(health::parse_release(&feed).unwrap().version, "9.9.9");
    let request = server.await??;
    assert!(request.starts_with("GET /releases/latest HTTP/1.1"), "{request}");
    assert!(request.to_ascii_lowercase().contains("user-agent: noise/"), "{request}");
    assert!(health::fetch_feed("http://example.com/feed").await.is_err(), "plain HTTP elsewhere is refused");
    Ok(())
}

// ---------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------

fn check(id: &str, state: &str) -> health::Check {
    health::Check {
        id: id.into(),
        label: id.into(),
        detail: String::new(),
        endpoint: "—".into(),
        state: state.into(),
        source: "server".into(),
        tested_by: None,
        tested_at_ms: None,
    }
}

#[test]
fn summary_and_checkpoint_comparison_come_from_the_checks() {
    let s = health::summarize(&[check("a", "ok"), check("b", "failed"), check("c", "untested")]);
    assert_eq!((s["state"].as_str(), s["text"].as_str()), (Some("failed"), Some("1 check failed")));
    let s = health::summarize(&[check("a", "ok"), check("c", "untested"), check("d", "untested")]);
    assert_eq!(s["text"], "2 checks untested");
    let s = health::summarize(&[check("a", "ok"), check("c", "stale")]);
    assert_eq!(s["state"], "stale");
    let s = health::summarize(&[check("a", "ok"), check("g", "warn")]);
    assert_eq!((s["state"].as_str(), s["text"].as_str()), (Some("warn"), Some("1 notice")));
    assert_eq!(health::summarize(&[check("a", "ok")])["text"], "all checks pass");
    // Reorder: no change (unknown ID "new" is not comparable).
    let saved = [check("https:a.example:443", "ok"), check("https:b.example:8443", "failed"), check("native", "untested"), check("webrtc", "ok")];
    let now = [check("https:b.example:8443", "failed"), check("https:a.example:443", "ok"), check("native", "ok"), check("webrtc", "failed"), check("new", "failed")];
    assert_eq!(health::worse_than(&now, &saved), ["webrtc"], "reordering HTTPS origins never triggers a downgrade");

    // Replace passing origin A with failing origin B (Sol's repro): both B (new failing
    // of same kind when checkpoint had a passing https) and A (was ok, now missing) are worse.
    let saved_a = [check("https:a.example:443", "ok")];
    assert_eq!(
        health::worse_than(&[check("https:b.example:443", "failed")], &saved_a),
        ["https:b.example:443", "https:a.example:443"]
    );
    // Replace passing origin A with untested origin B: missing passing A is worse.
    assert_eq!(
        health::worse_than(&[check("https:b.example:443", "untested")], &saved_a),
        ["https:a.example:443"]
    );
    // Present but untested after being ok: worse.
    assert_eq!(
        health::worse_than(&[check("https:a.example:443", "untested")], &saved_a),
        ["https:a.example:443"]
    );
    // Remove passing origin A completely (only config warn remains): A is worse.
    assert_eq!(
        health::worse_than(&[health::Check { source: "config".into(), ..check("https", "warn") }], &saved_a),
        ["https:a.example:443"]
    );
    // New failing HTTPS origin added while passing A remains: new failing B is worse.
    assert_eq!(
        health::worse_than(&[check("https:a.example:443", "ok"), check("https:b.example:8443", "failed")], &saved_a),
        ["https:b.example:8443"]
    );
    // New failing HTTPS origin when checkpoint had NO passing HTTPS check: not worse.
    assert!(
        health::worse_than(
            &[check("https:a.example:443", "failed"), check("https:b.example:8443", "failed")],
            &[check("https:a.example:443", "failed")],
        )
        .is_empty()
    );
    // Unknown IDs are never comparable: not when missing, and NOT even when
    // present in both snapshots with a lower rank (Sol's minor finding).
    assert!(
        health::worse_than(&[check("https:a.example:443", "ok")], &[check("https:a.example:443", "ok"), check("unknown_old", "ok")])
            .is_empty()
    );
    assert!(
        health::worse_than(&[check("unknown_id", "failed")], &[check("unknown_id", "ok")])
            .is_empty(),
        "unknown IDs in both snapshots must not be compared"
    );
    // A legacy checkpoint saved with the old positional `https` ID is treated
    // as not comparable, never as a downgrade (even when present in both).
    let legacy = [health::Check { source: "outside".into(), endpoint: "a.example:443".into(), ..check("https", "ok") }];
    assert!(health::worse_than(&[check("https:a.example:443", "failed")], &legacy).is_empty());
    assert!(health::worse_than(&[health::Check { source: "config".into(), ..check("https", "warn") }], &legacy).is_empty());
    assert!(
        health::worse_than(
            &[health::Check { source: "outside".into(), endpoint: "a.example:443".into(), ..check("https", "failed") }],
            &legacy,
        )
        .is_empty()
    );
}

// ---------------------------------------------------------------------------
// Probes (the Windows app side)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn webrtc_probe_is_answered_on_its_own_proof_of_the_token() -> Result<()> {
    let tokens = Arc::new(health::ProbeTokens::default());
    let token = tokens.issue(3)?;
    let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await?;
    let addr = socket.local_addr()?;
    let echo = tokens.clone();
    tokio::spawn(async move {
        let mut buf = [0u8; 64];
        while let Ok((n, from)) = socket.recv_from(&mut buf).await {
            if let Some(reply) = echo.echo(&buf[..n], from) {
                let _ = socket.send_to(&reply, from).await;
            }
        }
    });
    // No native leg at all: the WebRTC leg passes on its own proof.
    health::probe::webrtc(addr, &token).await?;
    let seen = tokens.peek(3);
    assert_eq!(seen, health::ProbeSeen { native: None, webrtc: Some("inside") });
    assert_eq!(seen.vantage(), "inside", "a WebRTC-only observation still has a vantage");
    // A token the host never issued gets no reply, and is not observed.
    let other = tokens.issue(4)?;
    assert!(health::probe::webrtc(addr, &[9; 16]).await.is_err());
    assert_eq!(tokens.peek(4), health::ProbeSeen::default());
    // The other request's own proof works for it.
    health::probe::webrtc(addr, &other).await?;
    assert_eq!(tokens.peek(4).webrtc, Some("inside"));
    Ok(())
}

fn client_leg(ok: bool, detail: Option<&str>) -> Option<health::ClientLeg> {
    Some(health::ClientLeg { ok, detail: detail.map(str::to_owned), ..Default::default() })
}

#[test]
fn a_leg_passes_only_with_a_host_observation_and_the_apps_confirmation() {
    // Both halves: a pass, with the vantage of that transport.
    assert_eq!(health::leg(client_leg(true, None), Some("outside")), json!({"ok": true, "vantage": "outside"}));
    // The host received it but the reply never reached the app: failed,
    // and the app's reading is kept.
    let lost = health::leg(client_leg(false, Some("no reply from host:47990")), Some("outside"));
    assert_eq!((lost["ok"].clone(), lost["vantage"].clone()), (json!(false), json!("outside")));
    assert_eq!(lost["detail"], "no reply from host:47990");
    // The app claims success the host never saw: failed.
    let claimed = health::leg(client_leg(true, None), None);
    assert_eq!(claimed["ok"], false);
    assert!(claimed["detail"].as_str().unwrap().contains("never received"));
    // Neither half: failed with the app's detail.
    assert_eq!(health::leg(client_leg(false, Some("timeout")), None)["detail"], "timeout");
    // Skipped by the app's safety check, or not reported: untested.
    let skipped = health::ClientLeg { skipped: true, detail: Some("not tested: a multicast address".into()), ..Default::default() };
    let skipped = health::leg(Some(skipped), None);
    assert_eq!((skipped["ok"].clone(), skipped["untested"].clone()), (json!(false), json!(true)));
    assert_eq!(skipped["detail"], "not tested: a multicast address");
    assert_eq!(health::leg(None, None)["untested"], true);
    // The summary vantage is the native leg's, else the WebRTC leg's.
    let seen = health::ProbeSeen { native: None, webrtc: Some("outside") };
    assert_eq!(seen.vantage(), "outside");
    assert_eq!(health::ProbeSeen::default().vantage(), "unknown");
}

#[tokio::test]
async fn https_probe_reads_the_certificate_expiry() -> Result<()> {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()])?;
    let der = cert.cert.der().clone();
    let key: rustls::pki_types::PrivateKeyDer =
        rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![der.clone()], key)?;
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let _ = acceptor.accept(tcp).await;
            });
        }
    });
    let mut roots = rustls::RootCertStore::empty();
    roots.add(der)?;
    let until = health::probe::https(&format!("https://localhost:{port}"), Some(roots)).await?;
    assert!(until > now_ms(), "expiry in the future: {until}");
    // Without the test root the handshake is refused.
    assert!(health::probe::https(&format!("https://localhost:{port}"), None).await.is_err());
    Ok(())
}

#[test]
fn probe_plan_refuses_a_reply_that_does_not_fit() {
    let accepted = json!({"token": "00112233445566778899aabbccddeeff", "pin": "ab".repeat(32),
        "native": {"host": null, "port": 47990, "transport": "tcp"}, "webrtc": "203.0.113.10:47991"});
    let plan = health::probe::plan("https://afterhours.example", &accepted).unwrap();
    assert_eq!(plan.transport, transport::NativeTransport::Tcp);
    // The server's advertised WebRTC address is probed even when it is not
    // what the origin's name resolves to (a proxied origin, a direct port).
    assert_eq!(plan.webrtc, Some("203.0.113.10:47991".parse().unwrap()));
    // Without a configured public native endpoint: the origin's host.
    assert_eq!(plan.native, Ok(("afterhours.example".to_owned(), 47990)));
    // The token never shows in Debug output.
    assert!(!format!("{plan:?}").contains("00112233445566778899aabbccddeeff"));
    let mut configured = accepted.clone();
    configured["native"] = json!({"host": "native.afterhours.example", "port": 50000, "transport": "udp"});
    let plan = health::probe::plan("https://afterhours.example", &configured).unwrap();
    assert_eq!(plan.native, Ok(("native.afterhours.example".to_owned(), 50000)));
    configured["native"]["host"] = json!("bad host/name");
    assert!(health::probe::plan("https://afterhours.example", &configured).is_err());
    let mut no_token = accepted.clone();
    no_token["token"] = json!("short");
    assert!(health::probe::plan("https://afterhours.example", &no_token).is_err());
    let mut no_port = accepted.clone();
    no_port["native"]["port"] = json!(0);
    assert!(health::probe::plan("https://afterhours.example", &no_port).is_err());
    // A server without a valid native endpoint says why; the plan keeps it.
    let mut invalid = accepted;
    invalid["native"] = json!({"untested": "invalid NOISE_NATIVE_PUBLIC_ADDR (port 0)", "transport": "udp"});
    let plan = health::probe::plan("https://afterhours.example", &invalid).unwrap();
    assert_eq!(plan.native, Err("invalid NOISE_NATIVE_PUBLIC_ADDR (port 0)".to_owned()));
}

#[tokio::test]
async fn an_invalid_native_endpoint_is_reported_untested_with_the_reason() -> Result<()> {
    let plan = health::probe::plan(
        "https://afterhours.example",
        &json!({"token": "00112233445566778899aabbccddeeff", "pin": "ab".repeat(32),
            "native": {"untested": "invalid NOISE_NATIVE_PUBLIC_ADDR (port 0)", "transport": "udp"}}),
    )?;
    let mut plan = plan;
    plan.https_origin = None;
    let report = health::probe::run(&plan, None).await;
    assert_eq!(report["native"]["skipped"], true, "{report}");
    assert_eq!(report["native"]["detail"], "not tested: invalid NOISE_NATIVE_PUBLIC_ADDR (port 0)");
    Ok(())
}

#[tokio::test]
async fn the_native_probe_tries_every_address_within_its_budget() -> Result<()> {
    use std::sync::Mutex as StdMutex;
    let dead: std::net::SocketAddr = "192.0.2.1:47990".parse()?;
    let refused: std::net::SocketAddr = "198.51.100.2:47990".parse()?;
    let good: std::net::SocketAddr = "203.0.113.3:47990".parse()?;
    let multicast: std::net::SocketAddr = "224.0.0.1:47990".parse()?;
    let tried = Arc::new(StdMutex::new(Vec::new()));
    let probe = |tried: Arc<StdMutex<Vec<std::net::SocketAddr>>>| {
        move |addr: std::net::SocketAddr| {
            let tried = tried.clone();
            async move {
                tried.lock().unwrap().push(addr);
                if addr == dead {
                    // Never answers: only its share of the budget is spent.
                    std::future::pending::<()>().await;
                }
                anyhow::ensure!(addr == good, "refused by {addr}");
                Ok(())
            }
        }
    };
    let started = std::time::Instant::now();
    let budget = Duration::from_millis(900);
    // A dead and a refusing address first, an unsafe one skipped, then the
    // good one: it is reached in time.
    health::probe::native_any(&[dead, multicast, refused, dead, good], false, budget, probe(tried.clone())).await?;
    assert_eq!(*tried.lock().unwrap(), [dead, refused, good], "each eligible address once, unsafe ones never");
    assert!(started.elapsed() < budget, "{:?}", started.elapsed());
    // All fail: the last failure, within the budget.
    tried.lock().unwrap().clear();
    let started = std::time::Instant::now();
    let error = health::probe::native_any(&[dead, refused], false, budget, probe(tried.clone())).await.unwrap_err();
    assert!(error.to_string().contains("refused by"), "{error}");
    assert!(started.elapsed() < budget + Duration::from_millis(200));
    // Only unsafe addresses: none contacted, and it says why.
    tried.lock().unwrap().clear();
    let error = health::probe::native_any(&[multicast], false, budget, probe(tried.clone())).await.unwrap_err();
    assert!(error.to_string().contains("multicast") && tried.lock().unwrap().is_empty(), "{error}");
    Ok(())
}

/// One canned HTTP reply; returns the request it got.
async fn one_reply(listener: tokio::net::TcpListener, body: &'static str) -> Result<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut socket, _) = listener.accept().await?;
    let mut head = vec![0u8; 8192];
    let n = socket.read(&mut head).await?;
    socket
        .write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes())
        .await?;
    Ok(String::from_utf8_lossy(&head[..n]).to_string())
}

#[tokio::test]
async fn the_app_reads_the_endpoints_from_the_open_server_itself() -> Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    let server = tokio::spawn(one_reply(listener, r#"{"ok":true,"result":{"token":"00112233445566778899aabbccddeeff","native":{"host":null,"port":47990,"transport":"udp"}}}"#));
    let accepted = health::probe::accept(&origin, 12, "member-session").await?;
    assert_eq!(accepted["native"]["port"], 47990);
    let request = server.await??;
    assert!(request.starts_with("POST /api/v1/request HTTP/1.1"), "{request}");
    assert!(request.to_ascii_lowercase().contains("content-type: application/json"), "{request}");
    let body: Value = serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap_or_default())?;
    assert_eq!(body, json!({"session": "member-session", "request": {"area": "health",
        "command": {"op": "accept_reachability", "request_id": 12}}}));
    // A refusal is an error with the server's reason, never a plan.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    tokio::spawn(one_reply(listener, r#"{"ok":false,"error":"not_found"}"#));
    let refused = health::probe::accept(&origin, 12, "member-session").await.unwrap_err();
    assert!(refused.to_string().contains("not_found"), "{refused}");
    // Plain HTTP to another machine is refused before anything is sent.
    assert!(health::probe::accept("http://afterhours.example", 12, "member-session").await.is_err());
    Ok(())
}

#[test]
fn unsafe_probe_targets_are_not_contacted() {
    let check = |addr: &str, local| health::probe::unsafe_target(addr.parse().unwrap(), local);
    assert_eq!(check("203.0.113.10:47991", false), None);
    assert_eq!(check("192.168.1.10:47991", false), None, "a LAN server is fine");
    assert!(check("0.0.0.0:47991", false).is_some());
    assert!(check("[::]:47991", false).is_some());
    assert!(check("224.0.0.1:47991", false).is_some());
    assert!(check("[ff02::1]:47991", false).is_some());
    assert!(check("255.255.255.255:47991", false).is_some());
    assert!(check("203.0.113.10:0", false).is_some());
    assert!(check("127.0.0.1:47991", false).is_some(), "loopback while the server is elsewhere");
    assert!(check("[::ffff:127.0.0.1]:47991", false).is_some());
    assert_eq!(check("127.0.0.1:47991", true), None, "a server on this machine");
}

#[tokio::test]
async fn skipped_targets_report_as_untested_with_the_reason() -> Result<()> {
    // The server (on another machine) advertises a multicast WebRTC
    // address: the app does not send to it and says why.
    let plan = health::probe::plan(
        "https://afterhours.example",
        &json!({"token": "00112233445566778899aabbccddeeff", "pin": "ab".repeat(32),
            "native": {"host": "127.0.0.1", "port": 47990, "transport": "udp"}, "webrtc": "224.0.0.1:47991"}),
    )?;
    let mut plan = plan;
    plan.https_origin = None;
    let report = health::probe::run(&plan, None).await;
    assert_eq!(report["webrtc"]["skipped"], true, "{report}");
    assert!(report["webrtc"]["detail"].as_str().unwrap().contains("multicast"), "{report}");
    assert_eq!(report["native"]["skipped"], true, "loopback while the server is elsewhere: {report}");
    Ok(())
}

// ---------------------------------------------------------------------------
// The host API end to end
// ---------------------------------------------------------------------------

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

async fn bounded<T>(work: impl Future<Output = Result<T>>) -> Result<T> {
    timeout(TEST_LIMIT, work).await.context("test exceeded its time limit")?
}

fn random_secret() -> String {
    let mut bytes = [0u8; 32];
    SystemRandom::new().fill(&mut bytes).unwrap();
    URL_SAFE_NO_PAD.encode(bytes)
}

struct Host {
    dir: PathBuf,
    endpoint: Endpoint,
    addr: SocketAddr,
    task: JoinHandle<Result<()>>,
}

impl Host {
    async fn start(dir: &Path, budget: Option<u32>) -> Result<Self> {
        let endpoint = transport::server("127.0.0.1:0".parse()?, identity::server_config(dir)?)?;
        let addr = endpoint.local_addr()?;
        let owned = dir.to_path_buf();
        let serving = endpoint.clone();
        let task = tokio::spawn(async move { product::serve(serving, &owned, budget).await });
        let host = Self { dir: dir.to_path_buf(), endpoint, addr, task };
        let probe = Client::connect(&host).await?;
        ensure!(product::request(&probe.conn, b"PING").await? == b"PONG", "host not ready");
        Ok(host)
    }

    async fn stop(self) -> Result<()> {
        self.endpoint.close(0u8.into(), b"test host stopping");
        timeout(WAIT, self.task).await.context("host did not stop")???;
        timeout(WAIT, self.endpoint.wait_idle()).await.context("endpoint not idle")?;
        Ok(())
    }
}

struct Client {
    endpoint: Endpoint,
    conn: Connection,
}

impl Client {
    async fn connect(host: &Host) -> Result<Self> {
        let pin = identity::fingerprint(&host.dir.join("client"))?;
        let mode = transport::NativeTransport::configured()?;
        let endpoint = mode.client(host.addr, identity::pinned_client_config_for(pin, mode)?)?;
        let conn = timeout(WAIT, endpoint.connect(host.addr, identity::SERVER_NAME)?)
            .await
            .context("connect timed out")??;
        Ok(Self { endpoint, conn })
    }

    async fn call(&self, session: Option<&str>, area: &str, command: Value) -> Result<Value> {
        let envelope = json!({"session": session, "request": {"area": area, "command": command}});
        let bytes = product::request(&self.conn, &serde_json::to_vec(&envelope)?).await?;
        Ok(serde_json::from_slice(&bytes)?)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.conn.close(0u8.into(), b"client done");
        self.endpoint.close(0u8.into(), b"client done");
    }
}

fn ok(response: Value) -> Value {
    assert_eq!(response["ok"], true, "expected success, got {response}");
    response["result"].clone()
}

fn denied(response: &Value, code: &str) {
    assert_eq!(response["ok"], false, "expected denial `{code}`, got {response}");
    let error = response["error"].as_str().unwrap_or_default();
    assert!(error.contains(code), "expected error `{code}`, got {response}");
}

struct Server {
    _temp: TempDir,
    host: Host,
    client: Client,
    owner: String,
    mara: (String, i64),
    theo: (String, i64),
}

async fn server() -> Result<Server> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("state");
    identity::initialize(&dir)?;
    let mut db = product::open_store(&dir, true)?;
    let invite = accounts::bootstrap(&mut db)?["invite"].as_str().context("invite")?.to_owned();
    drop(db);
    let host = Host::start(&dir, None).await?;
    let client = Client::connect(&host).await?;
    let owner = random_secret();
    ok(client
        .call(None, "account", json!({"op": "join", "invite": invite, "join_secret": owner, "display_name": "Jamie"}))
        .await?);
    let mut members = Vec::new();
    for name in ["Mara", "Theo"] {
        let created = ok(client
            .call(Some(&owner), "account", json!({"op": "create_invite", "expires_at": now_ms() / 1000 + 3600, "max_uses": 1}))
            .await?);
        let secret = random_secret();
        let joined = ok(client
            .call(None, "account", json!({"op": "join", "invite": created["invite"], "join_secret": secret, "display_name": name}))
            .await?);
        members.push((secret, joined["member_id"].as_i64().context("member id")?));
    }
    let theo = members.pop().unwrap();
    let mara = members.pop().unwrap();
    Ok(Server { _temp: temp, host, client, owner, mara, theo })
}

async fn events_since(client: &Client, session: &str, since: u64) -> Result<Vec<Value>> {
    let reply = ok(client
        .call(Some(session), "events", json!({"op": "wait", "since": since, "timeout_ms": 300}))
        .await?);
    Ok(reply["events"].as_array().cloned().unwrap_or_default())
}

async fn cursor(client: &Client, session: &str) -> Result<u64> {
    let reply = ok(client.call(Some(session), "events", json!({"op": "wait", "since": 0})).await?);
    reply["seq"].as_u64().context("seq")
}

#[tokio::test]
async fn health_api_is_owner_only_and_has_the_kpi_shapes() -> Result<()> {
    bounded(async {
        let s = server().await?;
        let c = &s.client;
        // Members and guests get a clean refusal, for every owner op.
        for op in ["overview", "check_update", "save_checkpoint"] {
            denied(&c.call(Some(&s.mara.0), "health", json!({"op": op})).await?, "forbidden");
            denied(&c.call(None, "health", json!({"op": op})).await?, "unauthenticated");
            denied(&c.call(Some("not-a-session"), "health", json!({"op": op})).await?, "unauthenticated");
        }
        denied(
            &c.call(Some(&s.mara.0), "health", json!({"op": "request_reachability", "member_id": s.theo.1})).await?,
            "forbidden",
        );
        denied(&c.call(Some(&s.owner), "health", json!({"op": "overview", "extra": 1})).await?, "invalid_request");

        ok(c.call(Some(&s.mara.0), "account", json!({"op": "online_members", "client_id": "mara-1"})).await?);
        let o = ok(c.call(Some(&s.owner), "health", json!({"op": "overview"})).await?);
        assert_eq!(o["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(o["presence"]["members"], 3);
        assert_eq!(o["presence"]["online"], 1);
        assert_eq!(o["presence"]["in_voice"], 0);
        assert_eq!(o["presence"]["live_streams"], 0);
        assert_eq!(o["presence"]["viewers"], 0);
        assert_eq!(o["video"]["budget_kbps"], Value::Null, "no budget: the tile says so");
        assert_eq!(o["video"]["bucket_ms"], BUCKET_MS);
        assert_eq!(o["video"]["history"].as_array().unwrap().len(), BUCKETS);
        for key in ["cpu_percent", "memory_bytes", "memory_limit_bytes", "source"] {
            assert!(o["container"].get(key).is_some(), "container.{key}");
        }
        assert!(o["volume"]["data_bytes"].as_u64().unwrap() > 0);
        assert_eq!(o["volume"]["writable"], true);
        assert_eq!(o["deployment"]["kind"], "unknown");
        assert_eq!(o["steps"]["generic"], true);
        assert_eq!(o["update"], Value::Null, "the update check is off until the owner asks");
        let ids: Vec<&str> = o["checks"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
        assert_eq!(&ids[..3], ["https", "webrtc", "native"]);
        let native = &o["checks"][2];
        assert_eq!(native["state"], "untested");
        assert_eq!(native["source"], "server");
        assert!(native["endpoint"].as_str().unwrap().ends_with("/udp (native)"));
        assert_eq!(o["summary"]["state"], "untested");
        // Nothing from the environment or operator internals beyond the
        // documented variables (the static backup exclude flags in steps.backup
        // name runtime files like admin.port without revealing any value).
        let mut without_backup_cmd = o.clone();
        without_backup_cmd["steps"]["backup"] = Value::Null;
        let text = without_backup_cmd.to_string();
        for secret in ["KLIPY_API_KEY=", "private.der", "admin.port", &s.owner] {
            assert!(!text.contains(secret), "overview leaks {secret}");
        }
        // The checkpoint stores the checks, version and data schema version.
        assert_eq!(o["schema_version"], product::DATA_SCHEMA_VERSION);
        assert_eq!(o["recovery"]["kind"], "restore");
        let saved = ok(c.call(Some(&s.owner), "health", json!({"op": "save_checkpoint"})).await?);
        assert!(saved["saved_at_ms"].as_i64().unwrap() > 0);
        assert_eq!(saved["schema_version"], product::DATA_SCHEMA_VERSION);
        let o = ok(c.call(Some(&s.owner), "health", json!({"op": "overview"})).await?);
        assert_eq!(o["checkpoint"]["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(o["checkpoint"]["schema_version"], product::DATA_SCHEMA_VERSION);
        assert_eq!(o["checkpoint"]["worse"], json!([]));
        assert_eq!(o["recovery"]["kind"], "restart");
        s.host.stop().await
    })
    .await
}

#[tokio::test]
async fn reachability_requests_reach_only_their_member_and_store_who_and_when() -> Result<()> {
    bounded(async {
        let s = server().await?;
        let c = &s.client;
        let (mara, mara_id) = (&s.mara.0, s.mara.1);
        let theo = &s.theo.0;
        let seq_owner = cursor(c, &s.owner).await?;
        let seq_mara = cursor(c, mara).await?;
        let seq_theo = cursor(c, theo).await?;

        let asked = ok(c.call(Some(&s.owner), "health", json!({"op": "request_reachability", "member_id": mara_id})).await?);
        let request_id = asked["request_id"].as_i64().unwrap();
        denied(
            &c.call(Some(&s.owner), "health", json!({"op": "request_reachability", "member_id": mara_id})).await?,
            "conflict:pending",
        );
        denied(
            &c.call(Some(&s.owner), "health", json!({"op": "request_reachability", "member_id": 999})).await?,
            "not_found",
        );

        // Per-subscriber filtering: the request event goes to Mara only, the
        // health event to the owner only.
        let kinds = |events: Vec<Value>| events.iter().map(|e| e["kind"].as_str().unwrap_or("").to_owned()).collect::<Vec<_>>();
        let to_mara = kinds(events_since(c, mara, seq_mara).await?);
        assert!(to_mara.contains(&"reachability".to_owned()), "{to_mara:?}");
        assert!(!to_mara.contains(&"health".to_owned()), "{to_mara:?}");
        let to_owner = kinds(events_since(c, &s.owner, seq_owner).await?);
        assert!(to_owner.contains(&"health".to_owned()), "{to_owner:?}");
        assert!(!to_owner.contains(&"reachability".to_owned()), "{to_owner:?}");
        let to_theo = kinds(events_since(c, theo, seq_theo).await?);
        assert!(to_theo.is_empty(), "{to_theo:?}");

        // Mara sees who asked; Theo sees nothing and cannot answer it.
        let pending = ok(c.call(Some(mara), "health", json!({"op": "reachability_requests"})).await?);
        assert_eq!(pending["requests"][0]["request_id"], request_id);
        assert_eq!(pending["requests"][0]["requested_by"], "Jamie");
        let none = ok(c.call(Some(theo), "health", json!({"op": "reachability_requests"})).await?);
        assert_eq!(none["requests"], json!([]));
        denied(&c.call(Some(theo), "health", json!({"op": "accept_reachability", "request_id": request_id})).await?, "not_found");
        denied(
            &c.call(Some(mara), "health", json!({"op": "report_reachability", "request_id": request_id, "results": {}})).await?,
            "not_found",
        );

        // Mara accepts; her app runs the native probe with the token.
        let accepted = ok(c.call(Some(mara), "health", json!({"op": "accept_reachability", "request_id": request_id})).await?);
        // The public native endpoint, not the listener's own port: without
        // NOISE_NATIVE_PUBLIC_ADDR, the server's host name on 47990.
        assert_eq!(accepted["native"]["port"], 47990);
        assert_eq!(accepted["native"]["host"], Value::Null);
        assert_eq!(accepted["webrtc"], Value::Null, "no WebRTC gateway on this host");
        let plan = health::probe::plan(&format!("https://127.0.0.1:{}", s.host.addr.port()), &accepted)?;
        health::probe::native(s.host.addr, plan.transport, plan.pin, &plan.token).await?;
        // A wrong token is not recognised.
        assert!(health::probe::native(s.host.addr, plan.transport, plan.pin, &[1; 16]).await.is_err());
        // The native leg is consumed by its first success: a repeat with
        // the same token is refused.
        assert!(health::probe::native(s.host.addr, plan.transport, plan.pin, &plan.token).await.is_err());
        // A report another member tries first does not consume Mara's
        // observation (it is only forgotten once her report is stored).
        denied(
            &c.call(Some(theo), "health", json!({"op": "report_reachability", "request_id": request_id, "results": {"native": {"ok": true}}})).await?,
            "not_found",
        );
        // A pass needs the host's observation and the app's confirmation;
        // HTTPS is the app's own reading.
        let report = ok(c
            .call(
                Some(mara),
                "health",
                json!({"op": "report_reachability", "request_id": request_id, "results": {
                    "native": {"ok": true},
                    // This host has no HTTPS origin: a reading of any
                    // origin is no result for it.
                    "https": {"ok": true, "origin": "https://afterhours.example\u{7}", "detail": "reachable"}
                }}),
            )
            .await?);
        assert_eq!(report["vantage"], "inside", "a loopback probe is inside the network");
        assert_eq!(report["results"]["native"]["ok"], true);
        assert_eq!(report["results"]["https"]["untested"], true);
        assert_eq!(
            report["results"]["https"]["detail"],
            "not counted: the app tested https://afterhours.example, not one of this server's HTTPS origins"
        );
        denied(
            &c.call(Some(mara), "health", json!({"op": "report_reachability", "request_id": request_id, "results": {}})).await?,
            "not_found",
        );

        let o = ok(c.call(Some(&s.owner), "health", json!({"op": "overview"})).await?);
        assert_eq!(o["reachability"]["last"]["by"], "Mara");
        let at = o["reachability"]["last"]["at_ms"].as_i64().unwrap();
        assert!((now_ms() - at).abs() < 60_000);
        let native = o["checks"].as_array().unwrap().iter().find(|c| c["id"] == "native").unwrap().clone();
        assert_eq!(native["state"], "ok");
        assert_eq!(native["tested_by"], "Mara");
        assert_eq!(native["source"], "inside");
        assert_eq!(native["tested_at_ms"], at);

        // The host received the probe but the app never got its reply: not a
        // pass, and the app's reading is kept.
        let asked = ok(c.call(Some(&s.owner), "health", json!({"op": "request_reachability", "member_id": mara_id})).await?);
        let again = asked["request_id"].as_i64().unwrap();
        let accepted = ok(c.call(Some(mara), "health", json!({"op": "accept_reachability", "request_id": again})).await?);
        let plan = health::probe::plan(&format!("https://127.0.0.1:{}", s.host.addr.port()), &accepted)?;
        health::probe::native(s.host.addr, plan.transport, plan.pin, &plan.token).await?;
        let report = ok(c
            .call(Some(mara), "health", json!({"op": "report_reachability", "request_id": again, "results": {
                "native": {"ok": false, "detail": "no reply from 127.0.0.1"}
            }}))
            .await?);
        assert_eq!(report["results"]["native"]["ok"], false, "{report}");
        assert_eq!(report["results"]["native"]["vantage"], "inside");
        assert_eq!(report["results"]["native"]["detail"], "no reply from 127.0.0.1");
        let o = ok(c.call(Some(&s.owner), "health", json!({"op": "overview"})).await?);
        let native = o["checks"].as_array().unwrap().iter().find(|c| c["id"] == "native").unwrap().clone();
        assert_eq!((native["state"].clone(), native["source"].clone()), (json!("failed"), json!("inside")));
        assert_eq!(native["detail"], "no reply from 127.0.0.1");
        assert!(native["endpoint"].as_str().unwrap().starts_with("47990/"), "{native}");

        // Declined requests: the owner sees the answer, no report is stored.
        let asked = ok(c.call(Some(&s.owner), "health", json!({"op": "request_reachability", "member_id": s.theo.1})).await?);
        ok(c.call(Some(theo), "health", json!({"op": "decline_reachability", "request_id": asked["request_id"]})).await?);
        let o = ok(c.call(Some(&s.owner), "health", json!({"op": "overview"})).await?);
        assert_eq!(o["reachability"]["last"]["by"], "Mara");
        assert!(o["reachability"]["open"].as_array().unwrap().iter().any(|r| r["state"] == "declined" && r["member"] == "Theo"));

        // Stored: the report survives a restart.
        let dir = s.host.dir.clone();
        drop(s.client);
        s.host.stop().await?;
        let host = Host::start(&dir, Some(81_000)).await?;
        let c = Client::connect(&host).await?;
        let o = ok(c.call(Some(&s.owner), "health", json!({"op": "overview"})).await?);
        assert_eq!(o["reachability"]["last"]["by"], "Mara");
        assert_eq!(o["video"]["budget_kbps"], 81_000);
        drop(c);
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn video_frames_to_viewers_count_as_egress_and_reach_the_history() -> Result<()> {
    bounded(async {
        let s = server().await?;
        let c = &s.client;
        let voice = accounts::GENERAL_VOICE;
        let join = |session: String, role: Value| {
            let host = &s.host;
            async move {
                let client = Client::connect(host).await?;
                let joined = client.call(Some(&session), "media", json!({"channel": voice, "role": role})).await?;
                ok(joined);
                Ok::<_, anyhow::Error>(client)
            }
        };
        let video = join(s.owner.clone(), json!({"kind": "video", "track": 1})).await?;
        let mara = join(s.mara.0.clone(), json!({"kind": "watch", "tracks": [1]})).await?;
        let theo = join(s.theo.0.clone(), json!({"kind": "watch", "tracks": [1]})).await?;
        let o = ok(c.call(Some(&s.owner), "health", json!({"op": "overview"})).await?);
        assert_eq!(o["presence"]["live_streams"], 1);
        assert_eq!(o["presence"]["viewers"], 2);
        assert_eq!(o["video"]["total_bytes"], 0);

        let mut picture = vec![1u8; 20_000];
        picture[0] = 1;
        let picture = bytes::Bytes::from(picture);
        for _ in 0..5 {
            noise_relay::frame::send(&video.conn, picture.clone(), tokio::time::Instant::now() + WAIT).await?;
            for viewer in [&mara, &theo] {
                let got = timeout(WAIT, async {
                    let mut stream = viewer.conn.accept_uni().await?;
                    Ok::<_, anyhow::Error>(stream.read_to_end(noise_relay::frame::MAX_FRAME).await?)
                })
                .await
                .context("no frame relayed")??;
                assert_eq!(got.len(), picture.len());
            }
        }
        // Every copy delivered counts, once: 5 frames to 2 viewers.
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let o = ok(c.call(Some(&s.owner), "health", json!({"op": "overview"})).await?);
            if o["video"]["total_bytes"] == 2 * 5 * 20_000 {
                break;
            }
            ensure!(tokio::time::Instant::now() < deadline, "egress counter stuck at {}", o["video"]["total_bytes"]);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // The sampler (every 10 s) puts it in the current bucket.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
        let o = loop {
            let o = ok(c.call(Some(&s.owner), "health", json!({"op": "overview"})).await?);
            if o["video"]["history"][BUCKETS - 1]["kbps"].as_u64().is_some_and(|k| k > 0) {
                break o;
            }
            ensure!(tokio::time::Instant::now() < deadline, "no sample in the history");
            tokio::time::sleep(Duration::from_millis(250)).await;
        };
        assert!(o["video"]["peak"]["kbps"].as_u64().unwrap() > 0);
        assert_eq!(o["video"]["peak"]["start_ms"], o["video"]["history"][BUCKETS - 1]["start_ms"]);
        drop((video, mara, theo));
        s.host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_orderly_stop_saves_the_samples_since_the_last_tick() -> Result<()> {
    bounded(async {
        let s = server().await?;
        let voice = accounts::GENERAL_VOICE;
        let video = Client::connect(&s.host).await?;
        ok(video.call(Some(&s.owner), "media", json!({"channel": voice, "role": {"kind": "video", "track": 1}})).await?);
        let mara = Client::connect(&s.host).await?;
        ok(mara.call(Some(&s.mara.0), "media", json!({"channel": voice, "role": {"kind": "watch", "tracks": [1]}})).await?);
        let picture = bytes::Bytes::from(vec![1u8; 20_000]);
        noise_relay::frame::send(&video.conn, picture.clone(), tokio::time::Instant::now() + WAIT).await?;
        timeout(WAIT, async {
            let mut stream = mara.conn.accept_uni().await?;
            Ok::<_, anyhow::Error>(stream.read_to_end(noise_relay::frame::MAX_FRAME).await?)
        })
        .await
        .context("no frame relayed")??;
        // Wait until the relay task finishes adding the delivered frame to the
        // egress meter before stopping, still well before the sampler's 10 s tick.
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let o = ok(s.client.call(Some(&s.owner), "health", json!({"op": "overview"})).await?);
            if o["video"]["total_bytes"] == 20_000 {
                break;
            }
            ensure!(tokio::time::Instant::now() < deadline, "egress counter stuck at {}", o["video"]["total_bytes"]);
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        // Stop well before the sampler's first tick (10 s after start): only
        // the shutdown flush can have recorded and saved these bytes.
        drop((video, mara, s.client));
        let dir = s.host.dir.clone();
        s.host.stop().await?;
        // Connection tasks finishing after the stop may hold the state lock
        // a moment longer.
        let deadline = tokio::time::Instant::now() + WAIT;
        while product::host_running(&dir)? {
            ensure!(tokio::time::Instant::now() < deadline, "the stopped host kept its state lock");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let host = Host::start(&dir, None).await?;
        let c = Client::connect(&host).await?;
        let o = ok(c.call(Some(&s.owner), "health", json!({"op": "overview"})).await?);
        let history = o["video"]["history"].as_array().context("history")?;
        ensure!(
            history.iter().any(|p| p["kbps"].as_u64().is_some_and(|k| k > 0)),
            "the stop did not save the last samples: {history:?}"
        );
        drop(c);
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn https_probe_accepts_ipv6_literal_origin() -> Result<()> {
    let Ok(listener) = tokio::net::TcpListener::bind("[::1]:0").await else {
        return Ok(());
    };
    let port = listener.local_addr()?.port();
    let certified = rcgen::generate_simple_self_signed(vec!["::1".to_owned()])?;
    let cert = certified.cert.der().clone();
    let key = rustls::pki_types::PrivateKeyDer::try_from(certified.signing_key.serialize_der())
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], key)?;
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
    let serve = tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            let _ = acceptor.accept(stream).await;
        }
    });
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert)?;
    let until = health::probe::https(&format!("https://[::1]:{port}"), Some(roots)).await?;
    let _ = serve.await;
    assert!(until > 0, "expected leaf cert expiry ms, got {until}");
    Ok(())
}
