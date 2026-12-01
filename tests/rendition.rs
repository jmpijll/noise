//! Real FFmpeg/NVENC rendition through the relay. Skipped unless
//! `NOISE_TEST_FFMPEG` names an FFmpeg executable with av1_nvenc.
use std::{net::SocketAddr, path::PathBuf, process::Command, time::Duration};

use anyhow::{Result, ensure};
use bytes::Bytes;
use noise_relay::{
    av1::{self, IvfFrame, IvfHeader, SequenceHeader},
    frame,
    identity::{self, RoomKey},
    relay::{self, Role},
    rendition::{self, Config, Declined, Exit, Output, Source},
    rtc::media,
    transport,
};
use quinn::{Connection, Endpoint};
use tokio::time::{Instant, sleep_until, timeout};

fn ffmpeg() -> Option<PathBuf> {
    let path = std::env::var_os("NOISE_TEST_FFMPEG").map(PathBuf::from);
    if path.is_none() {
        eprintln!("skipped: set NOISE_TEST_FFMPEG to an FFmpeg with av1_nvenc");
    }
    path
}

/// 640x360 at 30 fps encoded once with av1_nvenc. `gop` 300 gives a single
/// key frame, like a file share that ignores key frame requests; `noisy`
/// makes the content hard enough that CBR output fills its bitrate.
fn fixture(
    ffmpeg: &PathBuf,
    dir: &std::path::Path,
    hdr: bool,
    frames: u32,
    gop: u32,
    noisy: bool,
) -> Result<Vec<IvfFrame>> {
    let path = dir.join(format!("{hdr}-{frames}-{gop}-{noisy}.ivf"));
    let colour = if hdr {
        "format=p010le,setparams=range=tv:color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc"
    } else {
        "format=nv12,setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709"
    };
    let noise = if noisy { "noise=alls=25:allf=t," } else { "" };
    let vf = format!("{noise}{colour}");
    let (frames, gop) = (frames.to_string(), gop.to_string());
    let status = Command::new(ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
        ])
        .arg("testsrc2=size=640x360:rate=30")
        .args([
            "-frames:v",
            &frames,
            "-vf",
            &vf,
            "-c:v",
            "av1_nvenc",
            "-preset",
            "p1",
        ])
        .args([
            "-tune", "ull", "-b:v", "6M", "-g", &gop, "-bf", "0", "-f", "ivf",
        ])
        .arg(&path)
        .status()?;
    ensure!(status.success(), "fixture encode failed");
    let mut reader = std::io::BufReader::new(std::fs::File::open(&path)?);
    let header = IvfHeader::read(&mut reader)?;
    ensure!(
        (header.fps_num, header.fps_den) == (30, 1),
        "fixture timebase"
    );
    let mut frames = Vec::new();
    while let Some(f) = IvfFrame::read_next(&mut reader, media::MAX_VIDEO_PAYLOAD)? {
        frames.push(f);
    }
    Ok(frames)
}

struct Relay {
    key: RoomKey,
    addr: SocketAddr,
    client: Endpoint,
    _server: Endpoint,
    _temp: tempfile::TempDir,
}

impl Relay {
    /// `budget` is the host's video upload budget in kbps (None: unlimited).
    fn start(budget: Option<u32>) -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let state = temp.path().join("state");
        identity::initialize(&state)?;
        let client_dir = state.join("client");
        let key = identity::room_key(&client_dir)?;
        let server = transport::server("127.0.0.1:0".parse()?, identity::server_config(&state)?)?;
        let addr = server.local_addr()?;
        tokio::spawn(relay::serve_with_budget(server.clone(), key, budget));
        let client = transport::client_bound(
            "127.0.0.1:0".parse()?,
            identity::client_config(&client_dir)?,
        )?;
        Ok(Self {
            key,
            addr,
            client,
            _server: server,
            _temp: temp,
        })
    }

    async fn join(&self, role: Role) -> Result<Connection> {
        let conn = self
            .client
            .connect(self.addr, identity::SERVER_NAME)?
            .await?;
        relay::join(&conn, &role, &self.key).await?;
        Ok(conn)
    }
}

/// Publish the fixture on track 1 in real time; returns send instants by RTP time.
async fn publish(conn: Connection, frames: Vec<IvfFrame>) -> Vec<(u32, Instant)> {
    let start = Instant::now() + Duration::from_millis(200);
    let mut sent = Vec::new();
    for (i, f) in frames.into_iter().enumerate() {
        let due = start + Duration::from_nanos(f.pts * 1_000_000_000 / 30);
        sleep_until(due).await;
        let rtp = (f.pts * 3000) as u32 + 7;
        let data = media::encode_av1(1, i as u8, rtp, f.is_keyframe, &f.payload).unwrap();
        let conn = conn.clone();
        tokio::spawn(
            async move { frame::send(&conn, data, due + Duration::from_millis(250)).await },
        );
        sent.push((rtp, Instant::now()));
    }
    sent
}

fn config(backend: rendition::Backend) -> Config {
    Config {
        backend,
        source: Source {
            track: 1,
            width: 640,
            height: 360,
            fps: 30,
        },
        output: Output {
            track: 2,
            width: 320,
            height: 180,
            fps: 15,
            kbps: 400,
        },
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn gpu_rendition_downscales_paces_and_stops() -> Result<()> {
    let Some(ffmpeg) = ffmpeg() else {
        return Ok(());
    };
    let dir = tempfile::tempdir()?;
    let mut frames = fixture(&ffmpeg, dir.path(), false, 120, 300, false)?;
    // Pause for half a second late in the fixture and resume between two
    // output slots. A smaller rendition must preserve those source timestamps.
    for frame in &mut frames[90..] {
        frame.pts += 15;
    }
    let backend = rendition::probe(ffmpeg).await?;
    eprintln!("backend: {backend:?}");
    let relay = Relay::start(None)?;
    let source = relay.join(Role::PublishFrames(1)).await?;
    let viewer = relay.join(Role::WatchFrames(vec![2])).await?;
    let watch = relay.join(Role::WatchFrames(vec![1])).await?;
    let output = relay.join(Role::PublishFrames(2)).await?;
    let (first_tx, first_rx) = tokio::sync::oneshot::channel();
    let worker = tokio::spawn(rendition::run(
        config(backend),
        watch,
        output.clone(),
        Some(first_tx),
    ));
    let publishing = tokio::spawn(publish(source.clone(), frames));

    // The derived stream must support a late viewer even though the source
    // never sends another keyframe or responds to a request.
    let late = tokio::spawn({
        let (client, addr, key) = (relay.client.clone(), relay.addr, relay.key);
        async move {
            tokio::time::sleep(Duration::from_millis(1700)).await;
            let late = client.connect(addr, identity::SERVER_NAME)?.await?;
            relay::join(&late, &Role::WatchFrames(vec![2]), &key).await?;
            let joined = Instant::now();
            loop {
                let raw = late
                    .accept_uni()
                    .await?
                    .read_to_end(frame::MAX_FRAME)
                    .await?;
                if media::decode(Bytes::from(raw))?.keyframe {
                    return anyhow::Ok(joined.elapsed());
                }
            }
        }
    });
    let mut received = Vec::new();
    let end = Instant::now() + Duration::from_secs(5);
    while let Ok(Ok(mut stream)) = timeout(end - Instant::now(), viewer.accept_uni()).await {
        let raw = stream.read_to_end(frame::MAX_FRAME).await?;
        received.push((media::decode(Bytes::from(raw))?, Instant::now()));
    }
    let acquisition = timeout(Duration::from_secs(2), late).await???;
    eprintln!("late viewer key frame after {acquisition:?}");
    assert!(acquisition < Duration::from_millis(250), "{acquisition:?}");
    let sent = publishing.await?;
    first_rx.await?;

    // The relay may forward a small delta before a larger earlier frame:
    // order by sequence (fewer than 256 frames, starting at 0).
    received.sort_by_key(|(m, _)| m.sequence);
    // Downscaled, SDR colour kept, starts on a key frame, sequence counts up.
    let (first, _) = &received[0];
    assert!(first.keyframe && first.track == 2 && first.codec == media::Codec::Av1);
    let header = SequenceHeader::find(&first.payload).unwrap()?;
    assert_eq!(
        (header.max_width, header.max_height, header.bit_depth),
        (320, 180, 8)
    );
    assert_eq!(
        (
            header.color_primaries,
            header.transfer_characteristics,
            header.matrix_coefficients
        ),
        (1, 1, 1)
    );
    // 120 frames at 30 fps capped to 15 fps: about 60 frames.
    assert!(
        (50..=62).contains(&received.len()),
        "{} frames",
        received.len()
    );
    let mut latencies = Vec::new();
    let mut source_gaps = 0;
    for pair in received.windows(2) {
        let (a, b) = (&pair[0].0, &pair[1].0);
        assert_eq!(b.sequence, a.sequence.wrapping_add(1));
        let step = b.rtp_time.wrapping_sub(a.rtp_time);
        if step > 12_000 {
            assert!((45_000..=60_000).contains(&step), "source gap {step}");
            source_gaps += 1;
        } else {
            assert!((3000..=12_000).contains(&step), "rtp step {step}");
        }
    }
    assert_eq!(source_gaps, 1);
    for (m, at) in &received {
        let (_, sent_at) = sent
            .iter()
            .find(|(rtp, _)| *rtp == m.rtp_time)
            .expect("source time kept");
        latencies.push(at.duration_since(*sent_at));
        assert_eq!(
            av1::analyze_av1_temporal_unit(&m.payload).is_keyframe,
            m.keyframe
        );
    }
    latencies.sort();
    let median = latencies[latencies.len() / 2];
    eprintln!(
        "frames={} keyframes={} median_latency={median:?} max_latency={:?}",
        received.len(),
        received.iter().filter(|(m, _)| m.keyframe).count(),
        latencies.last().unwrap()
    );
    assert!(median < Duration::from_millis(150));

    // The host revokes the rendition: the worker ends, closing its connections.
    output.close(0u8.into(), b"revoked");
    let exit = timeout(Duration::from_secs(3), worker).await???;
    assert_eq!(exit, Exit::PublishClosed);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn gpu_rendition_preserves_off_slot_recovery_keyframe() -> Result<()> {
    let Some(ffmpeg) = ffmpeg() else {
        return Ok(());
    };
    let dir = tempfile::tempdir()?;
    let frames = fixture(&ffmpeg, dir.path(), false, 65, 31, false)?;
    let key = &frames[31];
    assert!(key.is_keyframe && key.pts == 31);
    let expected_rtp = (key.pts * 3000 + 7) as u32;
    let backend = rendition::probe(ffmpeg).await?;
    let relay = Relay::start(None)?;
    let source = relay.join(Role::PublishFrames(1)).await?;
    let viewer = relay.join(Role::WatchFrames(vec![2])).await?;
    let watch = relay.join(Role::WatchFrames(vec![1])).await?;
    let publisher = relay.join(Role::PublishFrames(2)).await?;
    let worker = tokio::spawn(rendition::run(
        config(backend),
        watch,
        publisher.clone(),
        None,
    ));
    let sending = tokio::spawn(publish(source.clone(), frames));
    // Inputs 30 and 31 fall in the same output slot. Frame 31 should reach
    // the viewer as an independent picture with its original timestamp.
    let observed = timeout(Duration::from_secs(5), async {
        loop {
            let bytes = viewer
                .accept_uni()
                .await?
                .read_to_end(frame::MAX_FRAME)
                .await?;
            let unit = media::decode(Bytes::from(bytes))?;
            if unit.rtp_time == expected_rtp {
                break anyhow::Ok(
                    unit.keyframe && av1::analyze_av1_temporal_unit(&unit.payload).is_keyframe,
                );
            }
        }
    })
    .await;
    publisher.close(0u8.into(), b"finished");
    worker.await??;
    sending.await?;
    assert!(observed??);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn gpu_rendition_declines_actual_hdr_bitstream() -> Result<()> {
    let Some(ffmpeg) = ffmpeg() else {
        return Ok(());
    };
    let dir = tempfile::tempdir()?;
    let frames = fixture(&ffmpeg, dir.path(), true, 120, 300, false)?;
    let backend = rendition::probe(ffmpeg).await?;
    let relay = Relay::start(None)?;
    let source = relay.join(Role::PublishFrames(1)).await?;
    let watch = relay.join(Role::WatchFrames(vec![1])).await?;
    let output = relay.join(Role::PublishFrames(2)).await?;
    let worker = tokio::spawn(rendition::run(config(backend), watch.clone(), output, None));
    tokio::spawn(publish(source, frames));
    let error = timeout(Duration::from_secs(5), worker).await??.unwrap_err();
    assert_eq!(error.downcast_ref::<Declined>(), Some(&Declined::Hdr));
    assert!(
        watch.close_reason().is_some(),
        "connections closed on decline"
    );
    Ok(())
}

/// The worker registers its rate with the host allocator and follows it: a
/// second viewer halves the shared allocation, the encoder is replaced at a
/// source key frame, and output sequence numbers and source times continue.
#[tokio::test(flavor = "multi_thread")]
async fn gpu_rendition_follows_host_allocation() -> Result<()> {
    let Some(ffmpeg) = ffmpeg() else {
        return Ok(());
    };
    let dir = tempfile::tempdir()?;
    let frames = fixture(&ffmpeg, dir.path(), false, 300, 30, true)?;
    let backend = rendition::probe(ffmpeg).await?;
    // One viewer gets 1200 of the requested 1500 kbps; two share 1200.
    let relay = Relay::start(Some(1200))?;
    let source = relay.join(Role::PublishFrames(1)).await?;
    let viewer = relay.join(Role::WatchFrames(vec![2])).await?;
    let watch = relay.join(Role::WatchFrames(vec![1])).await?;
    let output = relay.join(Role::PublishFrames(2)).await?;
    let mut config = config(backend);
    config.output.kbps = 1500;
    let worker = tokio::spawn(rendition::run(config, watch, output.clone(), None));
    let started = Instant::now();
    let publishing = tokio::spawn(publish(source.clone(), frames));
    let second = tokio::spawn({
        let (client, addr, key) = (relay.client.clone(), relay.addr, relay.key);
        async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let conn = client.connect(addr, identity::SERVER_NAME)?.await?;
            relay::join(&conn, &Role::WatchFrames(vec![2]), &key).await?;
            // Keep receiving so the relay does not stall this viewer.
            while let Ok(mut stream) = conn.accept_uni().await {
                let _ = stream.read_to_end(frame::MAX_FRAME).await;
            }
            anyhow::Ok(())
        }
    });
    let mut received = Vec::new();
    let end = started + Duration::from_secs(10);
    while let Ok(Ok(mut stream)) = timeout(end - Instant::now(), viewer.accept_uni()).await {
        let raw = stream.read_to_end(frame::MAX_FRAME).await?;
        let at = started.elapsed();
        received.push((media::decode(Bytes::from(raw))?, at));
    }
    let sent = publishing.await?;
    second.abort();

    received.sort_by_key(|(m, _)| m.sequence);
    assert!(received[0].0.keyframe);
    for pair in received.windows(2) {
        let (a, b) = (&pair[0].0, &pair[1].0);
        assert_eq!(b.sequence, a.sequence.wrapping_add(1), "no sequence gap");
        assert!(
            b.rtp_time.wrapping_sub(a.rtp_time) as i32 > 0,
            "rtp increases"
        );
    }
    for (m, _) in &received {
        assert!(
            sent.iter().any(|(rtp, _)| *rtp == m.rtp_time),
            "rtp {} is a source time",
            m.rtp_time
        );
        let header = SequenceHeader::find(&m.payload).transpose()?;
        if let Some(h) = header {
            assert_eq!((h.max_width, h.max_height), (320, 180));
        }
    }
    let kbps = |from: f64, to: f64| {
        let bytes: usize = received
            .iter()
            .filter(|(_, at)| (from..to).contains(&at.as_secs_f64()))
            .map(|(m, _)| m.payload.len())
            .sum();
        bytes as f64 * 8.0 / (to - from) / 1000.0
    };
    // The second viewer joins at 3 s; a switch may wait for SWITCH_INTERVAL
    // after a start-up switch, a source key frame and a fresh key frame.
    let (early, late) = (kbps(1.0, 3.0), kbps(8.5, 9.9));
    eprintln!(
        "frames={} early_kbps={early:.0} late_kbps={late:.0}",
        received.len()
    );
    assert!((700.0..=1500.0).contains(&early), "one viewer: {early}");
    assert!((300.0..=800.0).contains(&late), "two viewers: {late}");
    assert!(late < early * 0.75);
    // 15 fps for about 9.5 s of delivered output, without a stall.
    assert!(received.len() >= 125, "{} frames", received.len());

    output.close(0u8.into(), b"revoked");
    let exit = timeout(Duration::from_secs(3), worker).await???;
    assert_eq!(exit, Exit::PublishClosed);
    Ok(())
}
