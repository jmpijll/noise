//! Test-only entry for the six-watch browser harness. Exercise the actual
//! desktop capture worker and pacing with no picker or arbitrary HWND input.
use super::*;
use crate::window_capture::{generated::GeneratedWindow, pool::Apartment};

#[derive(serde::Deserialize)]
struct Fixture {
    file: std::path::PathBuf,
    channel: i64,
    track: u8,
    duration: u32,
    manual: bool,
    #[serde(default)]
    pixels: bool,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "launched by scripts/browser/three-shares.mjs with a local synthetic server"]
async fn publish_generated_to_browser() -> Result<()> {
    let Ok(input) = std::env::var("NOISE_TEST_FIXTURE") else {
        return Ok(());
    };
    let Fixture {
        file,
        channel,
        track,
        duration,
        manual,
        pixels,
    } = serde_json::from_str(&input)?;
    ensure!(
        (21..=23).contains(&track) && (1..=300).contains(&duration),
        "invalid fixture"
    );
    let login = Login::load(&file)?;
    ensure!(
        login
            .address
            .parse::<std::net::SocketAddr>()?
            .ip()
            .is_loopback(),
        "expected local server"
    );
    let _apartment = Apartment::enter()?;
    let mut synthetic = GeneratedWindow::new(track - 20, 2560, 1440)?;
    let selected = SelectedSource::from_fixture(&synthetic)?;
    let (stop, signal) = watch::channel(false);
    let (status, mut observed) = watch::channel(ShareRateStatus::default());
    let control = ShareRateControl {
        status: Some(status),
        ..Default::default()
    };
    let settings = ShareSettings {
        fps: 60,
        requested_kbps: 12_000,
        color: CaptureColor::Sdr,
    };
    let live = LiveOptions {
        codec: crate::native_video::encoder::NativeCodec::Av1,
        video: LiveVideo {
            fps: settings.fps,
            requested_kbps: settings.requested_kbps,
            manual,
            resolution: 1440,
            cursor: false,
            maintain_fps: true,
        },
        link: None,
        preview: false,
        audio_lane: None,
        pause_gate: PauseGate::new(false),
        pause_on_minimize: true,
    };
    let started = Instant::now();
    let epoch = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    let mut cursor = 0u32;
    synthetic.start(
        started.into_std() + Duration::from_millis(150),
        60,
        duration * 60,
    )?;
    let mut task = tokio::spawn(async move {
        selected
            .publish_live(&login, channel, track, settings, signal, control, live)
            .await
    });
    let mut tick = tokio::time::interval(Downstream::POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let end = started + Duration::from_secs(duration.into());
    loop {
        tokio::select! {
            result = &mut task => {
                result??;
                break;
            }
            _ = tokio::time::sleep_until(end) => {
                stop.send_replace(true);
                task.await??;
                break;
            }
            _ = tick.tick() => {}
            changed = observed.changed() => {
                if changed.is_err() {
                    task.await??;
                    break;
                }
            }
        }
        if pixels {
            // Only advance beyond confirmed presents. A delayed or skipped
            // tick cannot cause us to miss a later successful presentation.
            let elapsed = started.elapsed().as_secs_f64();
            let limit = ((elapsed * 60.0) as u32 + 1).min(duration * 60);
            let mut rows = Vec::new();
            let pending = cursor..limit;
            for id in pending {
                if let Some(at) = synthetic.presented(id) {
                    let stamp = epoch + at.duration_since(started.into_std());
                    rows.push((id, stamp.as_micros()));
                    cursor = id + 1;
                }
            }
            if !rows.is_empty() {
                eprintln!("source_presents={}", serde_json::to_string(&rows)?);
            }
        }
        let s = *observed.borrow_and_update();
        eprintln!("viewer_feedback={}", serde_json::json!({
            "track": track, "elapsed_ms": started.elapsed().as_millis(),
            "at_ms": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis(),
            "grant": s.host_grant_kbps, "ceiling": s.viewer_ceiling_kbps,
            "effective": s.effective_kbps, "uplink": s.uplink_ceiling_kbps,
        }));
    }
    Ok(())
}
