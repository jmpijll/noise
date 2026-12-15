//! Timed synthetic video. Replay closed one-second AV1, H.264 or HEVC GOPs.
//! Optional NVENC mode includes real encode and in-place rate changes in
//! the deadline. Neither path captures a window or reads an audio device.
use super::*;
use noise_relay::native_video::encoder::NativeCodec;
use std::io::{BufReader, Read};

pub(super) fn codec() -> Result<NativeCodec> {
    match std::env::var("NOISE_TEST_REPLAY_CODEC").ok().as_deref() {
        None | Some("av1") => Ok(NativeCodec::Av1),
        Some("h264") if std::env::var_os("NOISE_TEST_AV1_REPLAY").is_some() => {
            Ok(NativeCodec::H264)
        }
        Some("h265") if std::env::var_os("NOISE_TEST_AV1_REPLAY").is_some() => {
            Ok(NativeCodec::Hevc)
        }
        _ => anyhow::bail!("unsupported test codec"),
    }
}

#[cfg(all(feature = "windows-capture", feature = "opus-audio"))]
pub(super) fn game_track(login: &Login, track: u8) -> Result<Option<u8>> {
    if std::env::var("NOISE_TEST_GAME_AUDIO").as_deref() != Ok("1") {
        return Ok(None);
    }
    ensure!(std::env::var_os("NOISE_TEST_AV1_REPLAY").is_some());
    ensure!(
        login
            .address
            .parse::<std::net::SocketAddr>()?
            .ip()
            .is_loopback()
    );
    ensure!((21..=23).contains(&track));
    Ok(Some(track + 100))
}

/// One integral number of cycles per 10 ms stereo block. Keep game tones
/// separate from the voice frequencies and bind them to the live video.
#[cfg(all(feature = "windows-capture", feature = "opus-audio"))]
pub(super) fn tones(
    mut lane: noise_relay::client::audio::Publisher,
    track: u8,
    seconds: u32,
) -> Result<()> {
    use noise_relay::client::audio::{FRAMES, RATE};
    let hz = f64::from(track - 21) * 300. + 900.;
    let blocks = match std::env::var("NOISE_TEST_GAME_PACKET_MS").ok().as_deref() {
        None | Some("10") => 1,
        Some("20") if cfg!(feature = "replay-timing") => 2,
        _ => anyhow::bail!("unsupported test Opus packet duration"),
    };
    let mut pcm = vec![0i16; FRAMES * 2 * blocks];
    for (i, pair) in pcm.chunks_exact_mut(2).enumerate() {
        pair.fill(((std::f64::consts::TAU * hz * i as f64 / f64::from(RATE)).sin() * 5000.) as i16);
    }
    let pace = noise_relay::window_capture::replay_pacer();
    let epoch = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    let start = std::time::Instant::now();
    let mut previous = None;
    let mut longest = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
    // Controlled head-of-line delays on one synthetic publisher only. The
    // other four game receivers keep their regular source cadence.
    let inject = track == 23 && std::env::var("NOISE_TEST_AUDIO_JITTER").as_deref() == Ok("1");
    let mut delayed = None;
    for n in (0..(u64::from(seconds) + 2) * 100).step_by(blocks) {
        let due = start + Duration::from_millis(n * 10);
        let extra_ms = if inject && n >= 800 && n.is_multiple_of(400) {
            [3, 6, 9, 15, 25][((n / 400 - 2) % 5) as usize]
        } else {
            0
        };
        pace(due + Duration::from_millis(extra_ms));
        if !lane.game_active()? {
            break;
        }
        lane.send(n * FRAMES as u64, &pcm)?;
        // Timestamp the return from the publisher, not the scheduled tick.
        // This is a local handoff, not proof of delivery on the wire.
        let sent = std::time::Instant::now();
        if let Some(last) = previous.replace(sent) {
            let gap = sent.duration_since(last);
            if extra_ms > 0 {
                delayed = Some(json!({
                    "extraMs":extra_ms, "gapUs":gap.as_micros(),
                    "atUs":(epoch + sent.duration_since(start)).as_micros(),
                    "lateUs":sent.saturating_duration_since(due).as_micros(),
                }));
            }
            if gap > longest.0 {
                longest = (
                    gap,
                    epoch + sent.duration_since(start),
                    sent.saturating_duration_since(due),
                );
            }
        }
        if (n + blocks as u64).is_multiple_of(100) {
            eprintln!(
                "replay_audio={}",
                json!({"gapUs": longest.0.as_micros(), "atUs": longest.1.as_micros(),
                    "lateUs": longest.2.as_micros(), "delayed":delayed.take()})
            );
            longest = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
        }
    }
    Ok(())
}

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
        ensure!(unit.track == f.track && unit.codec == codec()?.media());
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
#[ignore = "scripts/browser/three-shares.mjs with synthetic local fixtures"]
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
    // Longer repeated congestion tests are limited to the closed GOP
    // fixture. Keep live GPU test sessions on their original time bound.
    let limit = if std::env::var("NOISE_TEST_REPLAY_NVENC").as_deref() == Ok("1") {
        300
    } else {
        720
    };
    ensure!((21..=23).contains(&f.track) && (1..=limit).contains(&f.duration));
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

// Network-only control. Keep the 1200 kbps H.264 prediction chain
// intact and reproduce the other rung's picture sizes with Annex B
// filler data (NAL type 12). No decoded quality or encode-cost claims.
fn sized_picture(base: &[u8], bytes: usize) -> Vec<u8> {
    let mut picture = base.to_vec();
    if bytes >= base.len() + 6 {
        picture.extend([0, 0, 0, 1, 12]);
        picture.resize(bytes - 1, 0xff);
        picture.push(0x80);
    }
    picture
}

#[test]
fn transport_fixture_never_truncates_a_picture_or_adds_a_partial_nal() {
    let source = [0, 0, 0, 1, 0x41, 0x81];
    for bytes in [0, 6, 8, 11] {
        assert_eq!(sized_picture(&source, bytes), source);
    }
    for bytes in [12, 13, 30_000] {
        let p = sized_picture(&source, bytes);
        assert_eq!(&p[..source.len()], &source);
        assert_eq!(p.len(), bytes);
        assert_eq!(&p[6..11], &[0, 0, 0, 1, 12]);
        assert!(p[11..bytes - 1].iter().all(|&b| b == 0xff));
        assert_eq!(p[bytes - 1], 0x80);
    }
}

fn read_gop(dir: &Path, kbps: u32, codec: media::Codec) -> Result<Vec<Vec<u8>>> {
    let suffix = match codec {
        media::Codec::Av1 => "ivf",
        media::Codec::H264 => "h264",
        media::Codec::H265 => "h265",
        _ => anyhow::bail!("unsupported replay codec"),
    };
    let file = std::fs::File::open(dir.join(format!("{kbps}.{suffix}")))?;
    if codec == media::Codec::Av1 {
        return parse_gop(&mut BufReader::new(file));
    }
    let mut data = Vec::new();
    file.take(8_000_001).read_to_end(&mut data)?;
    ensure!(data.len() <= 8_000_000);
    annex_b_gop(&data, codec == media::Codec::H265)
}

// Only for the generated closed GOP, never arbitrary video. Delimit pictures
// at AUDs, not slices. Preserve the start codes and parameter sets verbatim.
fn annex_b_gop(data: &[u8], hevc: bool) -> Result<Vec<Vec<u8>>> {
    let mut starts = Vec::with_capacity(61);
    let mut picture = false;
    let (mut vps, mut sps, mut pps) = (!hevc, false, false);
    for (offset, nal) in data.windows(4).enumerate() {
        if nal[..3] != [0, 0, 1] {
            continue;
        }
        let kind = if hevc {
            (nal[3] >> 1) & 63
        } else {
            nal[3] & 31
        };
        match (hevc, kind) {
            (true, 35) | (false, 9) => {
                let start = if offset > 0 && data[offset - 1] == 0 {
                    offset - 1
                } else {
                    offset
                };
                ensure!(
                    starts.len() < 60
                        && if starts.is_empty() {
                            start == 0
                        } else {
                            picture
                        }
                );
                starts.push(start);
                picture = false;
            }
            (true, 32..=34) | (false, 7 | 8) => {
                ensure!(starts.len() == 1 && !picture, "unexpected parameter set");
                match kind {
                    32 => vps = true,
                    33 | 7 => sps = true,
                    _ => pps = true,
                }
            }
            (true, 19 | 20) | (false, 5) => {
                ensure!(
                    starts.len() == 1 && vps && sps && pps,
                    "expected initial closed IDR"
                );
                picture = true;
            }
            (true, 0 | 1) | (false, 1) => {
                ensure!(starts.len() > 1, "delta without initial IDR");
                picture = true;
            }
            (true, 2..=31) | (false, 2..=4) => anyhow::bail!("unexpected picture type"),
            _ => {}
        }
    }
    ensure!(
        starts.len() == 60 && picture,
        "expected 60 complete access units"
    );
    starts.push(data.len());
    starts
        .windows(2)
        .map(|w| {
            ensure!(w[1] - w[0] <= 1_000_000);
            Ok(data[w[0]..w[1]].to_vec())
        })
        .collect()
}

#[test]
fn closed_h26x_replay_preserves_multi_slice_pictures_and_rejects_bad_boundaries() {
    for hevc in [false, true] {
        let mut frames = Vec::new();
        for i in 0..60 {
            let mut frame = vec![0, 0, 0, 1, if hevc { 70 } else { 9 }, 1, 0x10];
            let nals: &[u8] = match (hevc, i) {
                (true, 0) => &[64, 66, 68, 40],
                (true, _) => &[2, 2],
                (false, 0) => &[7, 8, 5],
                (false, _) => &[1, 1],
            };
            for &nal in nals {
                frame.extend([0, 0, 1, nal, 1, 0x80]);
            }
            frames.push(frame);
        }
        let mut clip = frames.concat();
        assert_eq!(annex_b_gop(&clip, hevc).unwrap(), frames);
        assert!(annex_b_gop(&clip, !hevc).is_err());
        let mut bad = frames.clone();
        bad[1][10] = if hevc { 66 } else { 7 };
        assert!(annex_b_gop(&bad.concat(), hevc).is_err());
        if hevc {
            bad[1][10] = 42; // CRA mixed into a delta access unit
            assert!(annex_b_gop(&bad.concat(), true).is_err());
        }
        bad[1].truncate(7);
        assert!(annex_b_gop(&bad.concat(), hevc).is_err());
        assert!(annex_b_gop(&clip[..clip.len() - frames[59].len()], hevc).is_err());
        clip[10] = if hevc { 78 } else { 6 };
        assert!(annex_b_gop(&clip, hevc).is_err());
        frames.push(frames[1].clone());
        assert!(annex_b_gop(&frames.concat(), hevc).is_err());
    }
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

// Moving textured strips as in tests/support/native_switch.rs. Reuse
// the same texture and NV12 allocation throughout a publication.
struct MovingScene {
    encoder: Encoder,
    fps: u32,
    correction: EncodedRate,
    applied_kbps: u32,
    texture: Vec<u8>,
    pixels: Vec<u8>,
    resumed: Option<u32>,
}

impl MovingScene {
    fn new(config: EncoderConfig, track: u8, codec: NativeCodec) -> Result<Self> {
        ensure!((config.width, config.height) == (2560, 1440));
        // Match the Windows share-caps check. On a failed adapter, the
        // subsequent CUDA primary-context call can fault inside the driver.
        #[cfg(feature = "windows-capture")]
        {
            eprintln!("replay_stage=device");
            noise_relay::window_capture::check_native_capture_device()?;
        }
        eprintln!("replay_stage=opening");
        let encoder = Encoder::new_sdr(config, codec)?;
        eprintln!("replay_stage=opened");
        let pixels = vec![128; encoder.input_len()];
        let mut seed = u32::from(track);
        let texture = (0..4096 * 1440)
            .map(|p| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let tile = ((p / 48) ^ (p / (64 * 4096))) & 3;
                32 + tile as u8 * 40 + (seed >> 26) as u8
            })
            .collect();
        Ok(Self {
            encoder,
            fps: config.fps,
            correction: EncodedRate::default(),
            applied_kbps: 0,
            pixels,
            texture,
            resumed: None,
        })
    }

    fn encode(&mut self, tick: u32, rate: u32, key: bool) -> Result<(Bytes, bool)> {
        for (y, line) in self.pixels[..2560 * 1440]
            .chunks_exact_mut(2560)
            .enumerate()
        {
            let x = y * 4096 + (tick as usize * (3 + y / 120) + y / 8) % 1536;
            line.copy_from_slice(&self.texture[x..x + 2560]);
        }
        // Match SDR startup and resume in the capture worker. Rate
        // changes alone must not restart prediction as an IVF switch does.
        let age = tick - *self.resumed.get_or_insert(tick);
        let rate = self.correction.target(rate, age == 0);
        let kbps = if age == 0 {
            rate.min(10_000 * self.fps / 120)
        } else {
            noise_relay::native_video::encoder::cold_reference_kbps(rate, self.fps, age.into())
        };
        self.encoder.set_bitrate(kbps)?;
        self.applied_kbps = kbps;
        let bytes = self.encoder.encode(&self.pixels, key || age == 0)?;
        if kbps == rate {
            self.correction
                .observe(bytes.len() + media::VIDEO_HEADER, self.fps);
        }
        Ok((bytes, self.encoder.last_keyframe()))
    }
}

/// Isolate the same blocking worker and encoded picture path as a publisher
/// without opening a socket, browser, window, or capture device.
#[cfg(feature = "windows-capture")]
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "requires NVENC, synthetic 1440p input only"]
async fn encoder_preflight() -> Result<()> {
    let codec = match std::env::var("NOISE_TEST_REPLAY_CODEC").as_deref() {
        Ok("av1") => NativeCodec::Av1,
        Ok("h264") => NativeCodec::H264,
        Ok("hevc" | "h265") => NativeCodec::Hevc,
        _ => anyhow::bail!("set NOISE_TEST_REPLAY_CODEC to av1, h264 or hevc"),
    };
    let fps: u32 = std::env::var("NOISE_TEST_REPLAY_FPS")?.parse()?;
    ensure!(matches!(fps, 24 | 30 | 60));
    let _timer = crate::pipeline::TimerResolution::acquire()?;
    tokio::task::spawn_blocking(move || -> Result<()> {
        let config = EncoderConfig { width: 2560, height: 1440, fps, kbps: 12_000, gop: fps };
        let mut scene = MovingScene::new(config, 21, codec)?;
        let pace = noise_relay::window_capture::replay_pacer();
        let mut late = 0;
        let start = std::time::Instant::now();
        for (i, kbps) in [12_000, 12_000, 6_000, 6_000, 3_000, 3_000, 3_000, 7_500, 7_500, 7_500].into_iter().enumerate() {
            let mut lags = Vec::new();
            let mut bytes = 0;
            let mut keys = 0;
            for frame in 0..fps {
                let tick = i as u32 * fps + frame;
                let due = start + Duration::from_nanos(u64::from(tick) * 1_000_000_000 / u64::from(fps));
                pace(due);
                let (payload, key) = scene.encode(tick, kbps, false)?;
                let lag = due.elapsed();
                lags.push(lag.as_micros());
                late += usize::from(lag > Duration::from_millis(75));
                ensure!(!payload.is_empty());
                keys += usize::from(key);
                bytes += payload.len();
            }
            lags.sort_unstable();
            let p95 = lags[(lags.len() * 95).div_ceil(100) - 1];
            eprintln!("sample codec={codec:?} fps={fps} second={} grant={kbps} setting={} payload={} keys={keys} p95_us={p95} max_us={}", i + 1, scene.applied_kbps, bytes * 8 / 1000, lags.last().unwrap());
            ensure!(keys == 1, "unexpected GOP cadence");
        }
        drop(scene);
        eprintln!("replay_stage=closed late={late}");
        ensure!(late == 0, "encoder exceeded the 75 ms deadline");
        Ok(())
    }).await?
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
    let codec = codec()?.media();
    let mut scene = (std::env::var("NOISE_TEST_REPLAY_NVENC").as_deref() == Ok("1"))
        .then(|| MovingScene::new(config, track, self::codec()?))
        .transpose()?;
    if scene.is_some() {
        eprintln!("replay_stage=ready");
        eprintln!("replay_encoder=nvenc");
    }
    // Let the test parent end a run by closing its pipe. Drop the encoder
    // on its owning thread before the parent cleans up the local host.
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    if std::env::var("NOISE_TEST_REPLAY_STDIN").as_deref() == Ok("1") {
        let flag = stop.clone();
        std::thread::spawn(move || {
            let _ = std::io::stdin().read_exact(&mut [0u8]);
            flag.store(true, std::sync::atomic::Ordering::Release);
        });
    }
    let mut ladder = Vec::new();
    for kbps in [
        250, 500, 800, 1200, 1800, 2400, 3000, 3600, 4200, 4800, 5400, 6000, 6600, 7500, 9000,
        10500, 12000,
    ] {
        if scene.is_none() {
            ladder.push((kbps, read_gop(dir, kbps, codec)?));
        }
    }
    let sizing = std::env::var("NOISE_TEST_H264_SIZING").unwrap_or_default();
    let continuous = sizing == "continuous";
    if !sizing.is_empty() {
        ensure!(continuous || sizing == "restart");
        ensure!(scene.is_none() && codec == media::Codec::H264);
        let base = ladder
            .iter()
            .find(|(kbps, _)| *kbps == 1200)
            .context("missing prediction control")?
            .1
            .clone();
        for (_, pictures) in &mut ladder {
            for (picture, original) in pictures.iter_mut().zip(&base) {
                *picture = sized_picture(original, picture.len());
            }
        }
        eprintln!("replay_sizing={sizing}");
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
    let mut payload_bytes = 0usize;
    let mut largest = 0usize;
    let mut pictures = 0u32;
    let mut stable = true;
    let mut previous_rate = None;
    let mut frame = 0usize;
    let mut rung = 0;
    #[cfg(feature = "windows-capture")]
    let mut repair = noise_relay::window_capture::share::ViewerRecovery::default();
    for tick in 0..seconds * 60 {
        if stop.load(std::sync::atomic::Ordering::Acquire) {
            break;
        }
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
            if let Some(scene) = &mut scene {
                scene.resumed = None;
            }
            frame = 0;
            continue;
        }
        let encoded;
        let (payload, keyframe): (&[u8], bool) = if let Some(scene) = &mut scene {
            let (bytes, idr) = scene.encode(tick, rate, key)?;
            encoded = bytes;
            (&encoded, idr)
        } else {
            // Never splice inter-predicted frames across clips.
            if key || (!continuous && rate < ladder[rung].0 * 3 / 4) {
                frame = 0;
            }
            if frame == 0 || continuous {
                rung = ladder
                    .iter()
                    .rposition(|(kbps, _)| *kbps <= rate)
                    .context("effective rate below the replay ladder")?;
            }
            (&ladder[rung].1[frame], frame == 0)
        };
        if keyframe {
            #[cfg(feature = "windows-capture")]
            repair.on_keyframe();
            eprintln!("replay_key={}", start.elapsed().as_millis());
        }
        payload_bytes += payload.len();
        pictures += 1;
        stable &= previous_rate.replace(rate) == Some(rate);
        largest = largest.max(payload.len());
        if (tick + 1).is_multiple_of(60) {
            eprintln!(
                "replay_payload={}",
                json!({
                    "second": (tick + 1) / 60, "pictures": pictures,
                    "payloadKbps": payload_bytes * 8 / 1000, "largestBytes": largest, "targetKbps": rate,
                    "stable": stable,
                    "settingKbps": scene.as_ref().map(|s| s.applied_kbps),
                })
            );
            payload_bytes = 0;
            stable = true;
            largest = 0;
            pictures = 0;
        }
        let packet = media::encode_video_codec(
            codec,
            track,
            sequence,
            // A distinct phase identifies each source even though all
            // three clips share the same 60 fps cadence and art.
            tick * 1500 + u32::from(track),
            keyframe,
            payload,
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
    let hardware = scene.is_some();
    drop(scene);
    eprintln!("replay_stage=closed");
    Ok(SourceStats {
        composition: if hardware {
            "synthetic-nvenc"
        } else if codec != media::Codec::Av1 {
            "synthetic-annex-b"
        } else {
            "synthetic-ivf"
        },
        ..Default::default()
    })
}
