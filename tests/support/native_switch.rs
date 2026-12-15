//! Synthetic NV12 -> NVENC -> QUIC -> local Noise host -> WebRTC.
//! Times reassembled access units. Offline decode verifies decodability,
//! not browser presentation time. No capture APIs or audio devices.
use super::*;
use noise_relay::{
    client::{
        Login,
        publish::{VideoColor, VideoFormat, VideoPublisher},
    },
    control,
    native_video::encoder::{
        EncodedRate, Encoder, EncoderConfig, NativeCodec, cold_reference_kbps,
    },
};
use std::{
    io::Write,
    process::{Command, Stdio},
};

const HD: VideoFormat = VideoFormat {
    width: 1920,
    height: 1080,
    fps: 30,
    color: VideoColor::Sdr,
};
const QHD: VideoFormat = VideoFormat {
    width: 2560,
    height: 1440,
    fps: 60,
    color: VideoColor::Sdr,
};
const PHASES: [(VideoFormat, u32); 5] = [
    (QHD, 18_000),
    (QHD, 6_000),
    (HD, 6_000),
    (HD, 20_000),
    (QHD, 18_000),
];

fn encoder(format: VideoFormat, kbps: u32, codec: NativeCodec) -> Result<Encoder> {
    let enc = Encoder::new_sdr(
        EncoderConfig {
            width: format.width.into(),
            height: format.height.into(),
            fps: format.fps.into(),
            kbps,
            gop: format.fps.into(),
        },
        codec,
    )?;
    ensure!(
        enc.supports_cuda_surface(),
        "registered CUDA input unavailable"
    );
    Ok(enc)
}

// Independently moving strips over a deterministic tiled texture. Only
// the source pattern is precomputed, so each input picture is distinct.
fn texture() -> Vec<u8> {
    let mut seed = 7_u32;
    (0..4096 * 2160)
        .map(|p| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let tile = ((p / 48) ^ (p / (64 * 4096))) & 3;
            32 + tile as u8 * 40 + (seed >> 26) as u8
        })
        .collect()
}

fn paint(texture: &[u8], frame: &mut [u8], fmt: VideoFormat, tick: usize) {
    let w = fmt.width as usize;
    for (y, line) in frame[..w * fmt.height as usize]
        .chunks_exact_mut(w)
        .enumerate()
    {
        let offset = y * 4096 + (tick * (3 + y / 120) + y / 8) % (4096 - w).min(1536);
        line.copy_from_slice(&texture[offset..offset + w]);
    }
}

fn verify_decode(
    codec: NativeCodec,
    format: VideoFormat,
    frames: &[(Instant, Vec<u8>)],
) -> Result<()> {
    let fmt = if codec == NativeCodec::H264 {
        "h264"
    } else {
        "hevc"
    };
    let mut probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-f",
            fmt,
            "-show_entries",
            "stream=width,height,level,codec_name",
            "-of",
            "json",
            "pipe:0",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    probe.stdin.take().unwrap().write_all(&frames[0].1)?;
    let out = probe.wait_with_output()?;
    ensure!(
        out.status.success(),
        "missing independent frame after switch"
    );
    let info: Value = serde_json::from_slice(&out.stdout)?;
    let stream = &info["streams"][0];
    assert_eq!(stream["width"], format.width);
    assert_eq!(stream["height"], format.height);
    assert_eq!(stream["codec_name"], fmt);
    eprintln!("bitstream {stream}");
    if codec == NativeCodec::Hevc {
        let sps = frames[0]
            .1
            .windows(7)
            .find(|b| b.starts_with(&[0, 0, 1, 0x42, 1]))
            .context("HEVC SPS missing")?;
        eprintln!("HEVC high tier {}", sps[6] & 32 != 0);
    }
    let mut decoder = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-xerror",
            "-threads",
            "2",
            "-f",
            fmt,
            "-i",
            "pipe:0",
            "-fps_mode",
            "passthrough",
            "-f",
            "null",
            "-progress",
            "pipe:1",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = decoder.stdin.take().unwrap();
    let written = frames
        .iter()
        .try_for_each(|(_, bytes)| input.write_all(bytes));
    drop(input);
    let out = decoder.wait_with_output()?;
    written?;
    ensure!(out.status.success(), "{fmt} decode failed");
    let progress = String::from_utf8(out.stdout)?;
    let count = progress
        .lines()
        .rev()
        .find_map(|s| s.strip_prefix("frame="))
        .context("missing decoded count")?;
    assert_eq!(count.trim().parse::<usize>()?, frames.len());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "headless NVENC H.264 and HEVC throughput and switch check, requires ffmpeg and ffprobe"]
async fn native_h26x_live_switches() -> Result<()> {
    bounded(run()).await
}

async fn run() -> Result<()> {
    let texture = texture();
    let host = Host::start_with(Some(25_000)).await?;
    let gateway = host.gateway(|c| c.video_budget_kbps = Some(25_000)).await?;
    let viewer = host.member("Viewer").await?;
    let login = Login {
        pin: noise_relay::invite::format_pin(&identity::fingerprint(&host.dir.join("client"))?),
        session: host.member("Sender").await?,
        address: host.addr.to_string(),
        invite_hash: String::new(),
        transport: transport::NativeTransport::Udp,
    };
    for (track, codec) in [(21, NativeCodec::H264), (22, NativeCodec::Hevc)] {
        let publisher =
            VideoPublisher::join_video(&login, CHANNEL, track, QHD, true, None, codec.media())
                .await?;
        let generation = publisher
            .publication()
            .context("missing format generation")?
            .generation;
        let mut cfg = str0m_config().clear_codecs();
        if codec == NativeCodec::H264 {
            cfg.codec_config()
                .add_h264(114.into(), Some(115.into()), true, 0x640034);
        } else {
            cfg = cfg.enable_h265(true);
        }
        let (mut viewer, _) = browser_with_config(
            &gateway,
            &viewer,
            &[(Direction::Watch, Kind::Video, track)],
            Some(codec.media()),
            &[(track, generation)],
            cfg,
        )
        .await?;
        viewer.wait_connected().await?;
        let mut rx = std::mem::replace(&mut viewer.received, mpsc::unbounded_channel().1);
        let total: usize = PHASES.iter().map(|(f, _)| usize::from(f.fps) * 2).sum();
        let recv = tokio::spawn(async move {
            let mut frames = Vec::new();
            while frames.len() < total {
                let Ok(Some((_, frame))) = timeout(Duration::from_secs(2), rx.recv()).await else {
                    break;
                };
                frames.push((Instant::now(), frame));
            }
            frames
        });
        let sent = send_phases(&publisher, codec, &texture, PHASES, 2, |_| {}).await?;
        let frames = recv.await?;
        viewer.close.notify_one();
        publisher.connection.close(0u32.into(), b"done");
        if frames.len() != total {
            let missing: Vec<_> = sent
                .iter()
                .enumerate()
                .filter(|(_, s)| !frames.iter().any(|f| f.1.ends_with(&s.3)))
                .map(|(i, _)| i)
                .collect();
            eprintln!("{codec:?} missing packet tails {missing:?}");
        }
        assert_eq!(frames.len(), total, "{codec:?} incomplete delivery");
        let mut offset = 0;
        for (format, rate) in PHASES {
            let end = offset + usize::from(format.fps) * 2;
            let mut ages = Vec::new();
            let mut encode = Vec::new();
            let mut payload = 0;
            for i in offset..end {
                ensure!(
                    frames[i].1.ends_with(&sent[i].3),
                    "changed or reordered {codec:?} picture {i}"
                );
                ages.push(frames[i].0.duration_since(sent[i].0).as_micros());
                encode.push(sent[i].1);
                payload += sent[i].2;
            }
            ages.sort_unstable();
            encode.sort_unstable();
            let p95 = (end - offset) * 95 / 100;
            let gap = frames[offset.saturating_sub(1)..end]
                .windows(2)
                .map(|p| p[1].0.duration_since(p[0].0))
                .max()
                .unwrap();
            eprintln!(
                "{codec:?} {}p{} grant={rate} payload_kbps={} frames={} encode_us_p95={} arrival_us_p95={} gap_ms={:.1}",
                format.height,
                format.fps,
                payload * 8 / 2000,
                end - offset,
                encode[p95],
                ages[p95],
                gap.as_secs_f64() * 1000.
            );
            ensure!(
                ages[p95] <= 75_000 && gap <= Duration::from_millis(250),
                "delivery missed deadline"
            );
            let bins: Vec<_> = sent[offset..end]
                .chunks(usize::from(format.fps) / 2)
                .map(|set| set.iter().map(|s| s.2).sum::<usize>() * 8 / 500)
                .collect();
            eprintln!("500ms payload kbps {bins:?}");
            verify_decode(codec, format, &frames[offset..end])?;
            // This moving texture is deliberately busy enough to exercise
            // a real rate cut. Do not require CBR saturation on quiet input.
            if format == QHD {
                let ratio = (payload as f64 * 8.) / (2000. * f64::from(rate));
                ensure!(
                    (0.8..=1.1).contains(&ratio),
                    "QHD payload/grant ratio {ratio:.3}"
                );
            }
            offset = end;
        }
    }
    Ok(())
}

async fn send_phases(
    publisher: &VideoPublisher,
    codec: NativeCodec,
    texture: &[u8],
    phases: [(VideoFormat, u32); 5],
    seconds: u16,
    on_start: impl FnOnce(Instant),
) -> Result<Vec<(Instant, u64, usize, Vec<u8>)>> {
    let mut enc = encoder(phases[0].0, phases[0].1, codec)?;
    let mut rate_control = EncodedRate::default();
    let mut pixels = vec![128; enc.input_len()];
    let pace = noise_relay::window_capture::replay_pacer();
    let mut sent = Vec::new();
    let mut stamp = 90_000;
    let start = Instant::now();
    let epoch = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    eprintln!("epoch_us={}", epoch.as_micros());
    on_start(start);
    for (phase, (format, rate)) in phases.into_iter().enumerate() {
        let grant = control::video_target(&publisher.connection, rate).await?;
        assert_eq!(grant, rate);
        let replacement = phase > 0 && format != phases[phase - 1].0;
        if replacement {
            enc = encoder(format, grant, codec)?;
            rate_control = EncodedRate::default();
            pixels = vec![128; enc.input_len()];
            publisher.update_format(format).await?;
        }
        let first = sent.len();
        for tick in 0..format.fps * seconds {
            let due = start
                + Duration::from_secs(u64::from(seconds) * phase as u64)
                + Duration::from_secs_f64(f64::from(tick) / f64::from(format.fps));
            pace(due);
            paint(texture, &mut pixels, format, sent.len());
            let target = rate_control.target(grant, sent.is_empty());
            let fps = u32::from(format.fps);
            let kbps = if sent.is_empty() {
                target.min(10_000 * fps / 120)
            } else {
                cold_reference_kbps(target, fps, sent.len() as u64)
            };
            enc.set_bitrate(kbps)?;
            let bytes = enc.encode(&pixels, tick == 0)?;
            if kbps == target {
                rate_control.observe(bytes.len() + media::VIDEO_HEADER, fps);
            }
            if tick == 0 {
                assert!(enc.last_keyframe());
            }
            publisher
                .send_frame(
                    sent.len() as u8,
                    stamp,
                    enc.last_keyframe(),
                    &bytes,
                    (due + Duration::from_millis(75)
                        + if tick == 0 && (phase == 0 || replacement) {
                            noise_relay::frame::FIRST_KEYFRAME_GRACE
                        } else {
                            Duration::ZERO
                        })
                    .into(),
                )
                .await?;
            stamp += 90_000 / u32::from(format.fps);
            sent.push((
                due,
                enc.last_timing().total_us,
                bytes.len(),
                bytes[bytes.len().saturating_sub(24)..].to_vec(),
            ));
        }
        let bytes: usize = sent[first..].iter().map(|pic| pic.2).sum();
        eprintln!(
            "{}p{} grant={grant} payload_kbps={}",
            format.height,
            format.fps,
            bytes * 8 / (usize::from(seconds) * 1000)
        );
    }

    Ok(sent)
}

// The audio lane has one generation throughout. Simulate a hold between sources
// by advancing the PCM clock without sending for 500 ms. No audio devices.
#[cfg(feature = "opus-audio")]
fn tones(mut lane: noise_relay::client::audio::Publisher, start: Instant) -> Result<()> {
    use noise_relay::client::audio::{FRAMES, RATE};
    let pace = noise_relay::window_capture::replay_pacer();
    let mut pcm = [0i16; FRAMES * 2];
    for n in 0..2000 {
        pace(start + Duration::from_millis(n * 10));
        let hz = match n {
            0..800 => 600.,
            800..850 => continue,
            850..1600 => 1100.,
            _ => 600.,
        };
        for (i, pair) in pcm.chunks_exact_mut(2).enumerate() {
            pair.fill(
                ((std::f64::consts::TAU * hz * i as f64 / f64::from(RATE)).sin() * 5000.) as i16,
            );
        }
        lane.send(n * FRAMES as u64, &pcm)?;
    }
    Ok(())
}

// Started only by scripts/browser/native-switch.mjs with an ephemeral loopback login.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[cfg(feature = "opus-audio")]
#[ignore = "requires synthetic local viewer harness and NVENC"]
async fn emit_to_local_edge() -> Result<()> {
    let Ok(input) = std::env::var("NOISE_TEST_H26X") else {
        return Ok(());
    };
    let (login, channel, name, sharp): (Login, i64, String, bool) = serde_json::from_str(&input)?;
    ensure!(
        login
            .address
            .parse::<std::net::SocketAddr>()?
            .ip()
            .is_loopback()
    );
    let codec = match name.as_str() {
        "h265" => NativeCodec::Hevc,
        "h264" => NativeCodec::H264,
        _ => anyhow::bail!("unexpected codec"),
    };
    let mut phases = PHASES;
    if sharp {
        let uhd = VideoFormat {
            width: 3840,
            height: 2160,
            ..QHD
        };
        phases[0] = (uhd, 30_000);
        phases[1] = (uhd, 15_000);
        phases[4] = phases[0];
    }
    let texture = texture();
    let publisher = VideoPublisher::join_video(
        &login,
        channel,
        21,
        phases[0].0,
        true,
        Some(22),
        codec.media(),
    )
    .await?;
    let lane = noise_relay::client::audio::Publisher::open_game(
        &login,
        channel,
        22,
        publisher
            .publication()
            .context("missing parent publication")?,
    )
    .await?;
    timeout(Duration::from_secs(20), async {
        while control::video_target(&publisher.connection, phases[0].1).await? == 0 {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (begin, started) = tokio::sync::oneshot::channel();
    let audio = tokio::task::spawn_blocking(move || tones(lane, started.blocking_recv()?));
    let sent = send_phases(&publisher, codec, &texture, phases, 4, |at| {
        begin.send(at).unwrap()
    })
    .await?;
    audio.await??;
    eprintln!("sent={}", sent.len());
    tokio::time::sleep(Duration::from_secs(2)).await;
    publisher.connection.close(0u32.into(), b"done");
    Ok(())
}
