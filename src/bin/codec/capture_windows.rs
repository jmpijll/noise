use anyhow::{Context, Result, ensure};
use noise_relay::window_capture::{Config, Fixture, Report};
use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

pub(super) fn run(args: &[String]) -> Result<()> {
    let _timer = crate::pipeline::TimerResolution::acquire()?;
    let [width, height, fps, seconds, flags @ ..] = args else {
        anyhow::bail!("{}", crate::usage());
    };
    ensure!(
        flags.iter().all(|s| matches!(
            s.as_str(),
            "--single" | "--assert-cadence" | "--render-only" | "--resources"
        )),
        "unknown capture option"
    );
    let single = flags.iter().any(|s| s == "--single");
    let strict = flags.iter().any(|s| s == "--assert-cadence");
    let (width, height, fps, seconds) = (
        width.parse()?,
        height.parse()?,
        fps.parse::<u32>()?,
        seconds.parse::<u32>()?,
    );
    ensure!(
        (1..=120).contains(&seconds) && (1..=240).contains(&fps),
        "capture needs 1–120 seconds and 1–240 fps"
    );
    let count = if single { 1 } else { 2 };
    let duration = Duration::from_secs(u64::from(seconds));
    let resources = flags.iter().any(|s| s == "--resources");
    if flags.iter().any(|s| s == "--render-only") {
        let configs = (1..=count)
            .map(|track| Config {
                track,
                width,
                height,
                fps,
                frames: fps * seconds,
            })
            .collect::<Vec<_>>();
        let control =
            noise_relay::window_capture::render_control(&configs, duration, |start, end| {
                if resources {
                    crate::windows_load::sample(start, end, &[std::process::id()])
                } else {
                    thread::sleep(end.saturating_duration_since(Instant::now()));
                    Ok(serde_json::Value::Null)
                }
            })?;
        println!("{}", serde_json::to_string_pretty(&control)?);
        if strict {
            let required = u64::from(fps * seconds) * 95;
            ensure!(
                control["tracks"].as_array().unwrap().iter().all(|t| {
                    t["source_window"]["presented_frames"].as_u64().unwrap_or(0) * 100 >= required
                }),
                "render control missed cadence"
            );
        }
        return Ok(());
    }
    let mut usage = None;
    let reports = thread::scope(|scope| -> Result<Vec<Report>> {
        let (ready, initializations) = mpsc::channel();
        let mut starts = Vec::new();
        let mut workers = Vec::new();
        for track in 1..=count {
            let (release, clock) = mpsc::channel::<Instant>();
            starts.push(release);
            let ready = ready.clone();
            workers.push(scope.spawn(move || -> Result<Report> {
                let mut fixture = Fixture::open(Config {
                    track,
                    width,
                    height,
                    fps,
                    frames: fps * seconds,
                })?;
                ready.send(()).context("capture coordinator exited")?;
                drop(ready);
                let start = clock.recv().context("capture initialization cancelled")?;
                fixture.start(start)?;
                let end = start + duration;
                let drain_until = end + Duration::from_millis(100);
                while Instant::now() < drain_until {
                    fixture.next(Duration::from_millis(12))?;
                }
                Ok(fixture.finish(end)?.report)
            }));
        }
        drop(ready);
        if initializations.iter().count() == usize::from(count) {
            let start = Instant::now() + Duration::from_millis(80);
            for release in &starts {
                release.send(start).context("capture worker exited")?;
            }
            if resources {
                usage = Some(crate::windows_load::sample(
                    start,
                    start + duration,
                    &[std::process::id()],
                )?);
            }
        }
        drop(starts);
        // Collect every worker so its window and capture session are closed,
        // including when the other source failed to initialize.
        let completed = workers
            .into_iter()
            .map(|worker| {
                worker
                    .join()
                    .map_err(|_| anyhow::anyhow!("capture worker panicked"))
                    .and_then(|r| r)
            })
            .collect::<Vec<_>>();
        if let Some(error) = completed
            .iter()
            .filter_map(|r| r.as_ref().err())
            .find(|e| e.to_string() != "capture initialization cancelled")
        {
            anyhow::bail!("{error:#}");
        }
        completed.into_iter().collect()
    })?;
    let healthy = reports.iter().all(|r| {
        r.distinct_captured_within_sample >= 2 && r.unconfirmed_presents == 0 && r.foreign_ids == 0
    });
    let cadence = reports.iter().all(|r| r.cadence_and_deadline_met);
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "scope":"pixel-identified Windows Graphics Capture of this process's generated windows",
            "source_timestamp":"before the successful DXGI Present call",
            "sample_seconds":seconds, "drain_ms":100, "physical_scanout_observed":false,
            "resources":usage,
            "capture_verified":healthy, "all_sources_met_requested_cadence_and_deadline":cadence, "tracks":reports,
        }))?
    );
    ensure!(
        healthy,
        "generated-window capture did not verify advancing source IDs on every track"
    );
    ensure!(
        !strict || cadence,
        "generated-window capture missed the requested cadence or deadline"
    );
    Ok(())
}
