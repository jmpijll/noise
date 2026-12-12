//! Device-free transport test. Pre-encode one second per rung with libaom
//! (60 frames, lag 0, closed GOP). This cannot measure capture or encode time.
use super::*;
use std::io::{BufReader, Read};

/// A temporary seventh receiver, exercising the normal direct Watch path
/// without requiring a graphics adapter. This verifies compressed units only.
#[tokio::test]
#[ignore = "scripts/browser/three-shares.mjs with a local synthetic server"]
async fn watch() -> Result<()> {
    use noise_relay::{client, invite};
    let Ok(input) = std::env::var("NOISE_TEST_FIXTURE") else {
        return Ok(());
    };
    let f: Fixture = serde_json::from_str(&input)?;
    let login = Login::load(&f.file)?;
    ensure!(
        login
            .address
            .parse::<std::net::SocketAddr>()?
            .ip()
            .is_loopback()
    );
    ensure!(f.track == 21 && (1..=30).contains(&f.duration));
    let (endpoint, conn) = client::connect_with(
        &login.address,
        invite::parse_pin(&login.pin)?,
        login.transport,
    )
    .await?;
    client::publish::member_request(
        &conn,
        &login.session,
        "media",
        json!({"channel":f.channel,"role":{"kind":"watch","tracks":[f.track]}}),
    )
    .await?;
    let mut keys = 0usize;
    let mut count = 0usize;
    let mut gap = Duration::ZERO;
    let mut last = Instant::now();
    let end = last + Duration::from_secs(f.duration.into());
    while let Ok(received) = tokio::time::timeout_at(end, async {
        let mut stream = conn.accept_uni().await?;
        let data = stream.read_to_end(frame::MAX_FRAME).await?;
        media::decode(data.into())
    })
    .await
    {
        let unit = received?;
        ensure!(unit.track == f.track && unit.codec == media::Codec::Av1);
        keys += usize::from(unit.keyframe);
        count += 1;
        gap = gap.max(last.elapsed());
        last = Instant::now();
    }
    gap = gap.max(last.elapsed());
    conn.close(0u8.into(), b"done");
    let _ = tokio::time::timeout(Duration::from_secs(2), endpoint.wait_idle()).await;
    eprintln!(
        "direct_watch={}",
        json!({"frames":count, "keys":keys, "maxGapMs":gap.as_secs_f64()*1000.})
    );
    ensure!(keys > 0 && count >= f.duration as usize * 55 && gap <= Duration::from_millis(250));
    Ok(())
}

#[derive(serde::Deserialize)]
struct Fixture {
    file: std::path::PathBuf,
    channel: i64,
    track: u8,
    duration: u32,
    manual: bool,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "scripts/browser/three-shares.mjs with synthetic local IVF fixtures"]
async fn publish() -> Result<()> {
    let Ok(input) = std::env::var("NOISE_TEST_FIXTURE") else {
        return Ok(());
    };
    let f: Fixture = serde_json::from_str(&input)?;
    ensure!(
        Login::load(&f.file)?
            .address
            .parse::<std::net::SocketAddr>()?
            .ip()
            .is_loopback()
    );
    ensure!((21..=23).contains(&f.track) && (1..=300).contains(&f.duration));
    ensure!(std::env::var_os("NOISE_TEST_AV1_REPLAY").is_some());
    let config = EncoderConfig {
        width: 2560,
        height: 1440,
        fps: 60,
        kbps: 12_000,
        gop: 60,
    };
    run(&f.file, f.channel, f.track, config, f.duration, !f.manual).await
}

fn read_gop(file: &Path) -> Result<Vec<Vec<u8>>> {
    let mut input = BufReader::new(std::fs::File::open(file)?);
    parse_gop(&mut input)
}

fn parse_gop(input: &mut impl Read) -> Result<Vec<Vec<u8>>> {
    let mut header = [0; 32];
    input.read_exact(&mut header)?;
    ensure!(&header[..4] == b"DKIF" && &header[8..12] == b"AV01");
    ensure!(u16::from_le_bytes(header[12..14].try_into()?) == 2560);
    ensure!(u16::from_le_bytes(header[14..16].try_into()?) == 1440);
    ensure!(u16::from_le_bytes(header[4..6].try_into()?) == 0);
    ensure!(u16::from_le_bytes(header[6..8].try_into()?) == 32);
    let rate = u32::from_le_bytes(header[16..20].try_into()?);
    let scale = u32::from_le_bytes(header[20..24].try_into()?);
    ensure!(scale > 0 && scale.checked_mul(60) == Some(rate));
    let mut frames = Vec::with_capacity(60);
    for i in 0..60 {
        let mut unit = [0; 12];
        input.read_exact(&mut unit)?;
        let size = u32::from_le_bytes(unit[..4].try_into()?) as usize;
        ensure!((1..=1_000_000).contains(&size));
        ensure!(u64::from_le_bytes(unit[4..].try_into()?) == i);
        let mut data = vec![0; size];
        input.read_exact(&mut data)?;
        frames.push(data);
    }
    ensure!(input.read(&mut [0])? == 0, "expected exactly 60 frames");
    Ok(frames)
}

#[test]
fn reject_invalid_replay_clocks_and_partial_or_extra_pictures() {
    let mut clip = Vec::from(*b"DKIF");
    clip.extend([0, 0, 32, 0]);
    clip.extend(b"AV01");
    clip.extend(2560_u16.to_le_bytes());
    clip.extend(1440_u16.to_le_bytes());
    for x in [60_u32, 1, 60, 0] {
        clip.extend(x.to_le_bytes());
    }
    for i in 0_u64..60 {
        clip.extend(1_u32.to_le_bytes());
        clip.extend(i.to_le_bytes());
        clip.push(0);
    }
    assert_eq!(parse_gop(&mut clip.as_slice()).unwrap().len(), 60);
    assert!(parse_gop(&mut &clip[..clip.len() - 1]).is_err());
    for (offset, bad) in [(16, 30), (20, 0), (35, 255), (36, 1)] {
        let mut malformed = clip.clone();
        malformed[offset] = bad;
        assert!(parse_gop(&mut malformed.as_slice()).is_err());
    }
    clip.push(0);
    assert!(parse_gop(&mut clip.as_slice()).is_err());
}

pub(super) fn produce(
    dir: &Path,
    track: u8,
    config: EncoderConfig,
    seconds: u32,
    target: Arc<Mutex<VideoControl>>,
    tx: mpsc::Sender<Picture>,
    ready: oneshot::Sender<()>,
) -> Result<SourceStats> {
    ensure!((config.width, config.height, config.fps) == (2560, 1440, 60));
    let mut ladder = Vec::new();
    for kbps in [
        250, 500, 800, 1200, 1800, 2400, 3000, 3600, 4200, 4800, 5400, 6000, 6600, 7500, 9000,
        10500, 12000,
    ] {
        ladder.push((kbps, read_gop(&dir.join(format!("{kbps}.ivf")))?));
    }
    // A background process can still get 15.6 ms sleep rounding even
    // after timeBeginPeriod(1). Use the generated capture timer here too.
    #[cfg(feature = "windows-capture")]
    let pace = noise_relay::window_capture::replay_pacer();
    let _ = ready.send(());
    // The test host and all viewers use the same local clock. Anchor
    // the nominal schedule once, before the first tick. Preserve missed
    // deadlines if this thread oversleeps or a frame never arrives.
    let epoch = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    let start = Instant::now();
    eprintln!("replay_epoch_us={}", epoch.as_micros());
    let mut sequence = 0u8;
    let mut frame = 0usize;
    let mut rung = 0;
    #[cfg(feature = "windows-capture")]
    let mut repair = noise_relay::window_capture::share::ViewerRecovery::default();
    for tick in 0..seconds * 60 {
        let due = start + Duration::from_nanos(u64::from(tick) * 1_000_000_000 / 60);
        #[cfg(feature = "windows-capture")]
        pace(due.into_std());
        #[cfg(not(feature = "windows-capture"))]
        if let Some(wait) = due.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
        let (rate, key) = {
            let mut state = target.lock().unwrap();
            if state.rate > 0 && state.keyframe {
                eprintln!("replay_request={}", start.elapsed().as_millis());
            }
            // The desktop worker refreshes prediction after a viewer-driven
            // cut. Use the same state machine even when capture is bypassed.
            #[cfg(feature = "windows-capture")]
            if let Some(upload) = &state.upload {
                use noise_relay::window_capture::share::{ShareRateMode, ShareRateStatus};
                let status = ShareRateStatus::from_rates(
                    ShareRateMode::Auto,
                    config.kbps,
                    state.rate,
                    upload.effective(state.rate),
                    state.viewer_ceiling,
                );
                if repair.request(Instant::now(), ShareRateMode::Auto, status) {
                    state.keyframe = true;
                    eprintln!("replay_repair={}", start.elapsed().as_millis());
                }
            }
            (
                state.effective(),
                state.rate > 0 && std::mem::take(&mut state.keyframe),
            )
        };
        if rate == 0 {
            frame = 0;
            continue;
        }
        // Never splice inter-predicted frames across clips. Switch at the
        // next GOP or keyframe request, with immediate cuts for a steep drop.
        if key || rate < ladder[rung].0 * 3 / 4 {
            frame = 0;
        }
        if frame == 0 {
            eprintln!("replay_key={}", start.elapsed().as_millis());
            rung = ladder
                .iter()
                .rposition(|(kbps, _)| *kbps <= rate)
                .context("effective rate below the replay ladder")?;
        }
        let packet = media::encode_av1(
            track,
            sequence,
            // A distinct phase identifies each source even though all
            // three clips share the same 60 fps cadence and art.
            tick * 1500 + u32::from(track),
            frame == 0,
            &ladder[rung].1[frame],
        )?;
        if tx
            .blocking_send(Picture {
                packet,
                deadline: due + Duration::from_millis(75),
            })
            .is_err()
        {
            break;
        }
        frame = (frame + 1) % 60;
        sequence = sequence.wrapping_add(1);
    }
    Ok(SourceStats {
        composition: "synthetic-ivf",
        ..Default::default()
    })
}
