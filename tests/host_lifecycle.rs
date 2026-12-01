//! Real detached host, two independent launchers, and the private operator socket.
use std::{path::Path, process::Command};

use anyhow::{Result, ensure};
use serde_json::Value;

fn run(dir: &Path, operation: &str, args: &[&str]) -> Result<Vec<u8>> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_noise-server"));
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("NOISE_") {
            cmd.env_remove(name);
        }
    }
    let output = cmd.arg(operation).arg(dir).args(args).output()?;
    ensure!(
        output.status.success(),
        "{operation}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

fn json(dir: &Path, op: &str, args: &[&str]) -> Result<Value> {
    Ok(serde_json::from_slice(&run(dir, op, args)?)?)
}

struct StopOnDrop<'a>(&'a Path);
impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        let _ = run(self.0, "host-stop", &[]);
    }
}

#[test]
fn concurrent_background_start_reattaches_and_graceful_stop_allows_restart() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("private state with spaces");
    run(&dir, "init", &[])?;
    run(&dir, "bootstrap", &[])?;
    let _cleanup = StopOnDrop(&dir);
    assert_eq!(json(&dir, "host-status", &[])?["state"], "stopped");
    let start = || json(&dir, "host-start", &["127.0.0.1:0"]);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(start);
        let b = start();
        (a.join().unwrap(), b)
    });
    let (a, b) = (a?, b?);
    assert_eq!(a["state"], "running");
    assert_ne!(
        a["started"].as_bool().unwrap(),
        b["started"].as_bool().unwrap()
    );
    assert_eq!(a["process_id"], b["process_id"]);
    assert_eq!(a["listeners"], b["listeners"]);
    assert_eq!(a["listeners"], json(&dir, "host-status", &[])?["listeners"]);
    run(&dir, "check", &[a["listeners"]["native"].as_str().unwrap()])?;
    assert_eq!(json(&dir, "host-stop", &[])?["state"], "stopped");
    assert_eq!(json(&dir, "host-status", &[])?["state"], "stopped");
    assert_eq!(json(&dir, "host-stop", &[])?["state"], "stopped");
    let restarted = json(
        &dir,
        "host-start",
        &[a["listeners"]["native"].as_str().unwrap()],
    )?;
    assert_eq!(restarted["started"], true);
    assert_eq!(restarted["listeners"], a["listeners"]);
    run(
        &dir,
        "check",
        &[restarted["listeners"]["native"].as_str().unwrap()],
    )?;
    Ok(())
}
