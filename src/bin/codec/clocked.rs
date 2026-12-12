//! A synthetic source that produces each numbered image on the host clock.
//! The encoder cannot read a frame before the source releases its pixels.

use std::{
    process::Stdio,
    sync::{Arc, OnceLock},
};

use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use noise_relay::av1::{self, IvfFrame, IvfHeader};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::{mpsc, oneshot},
    time::{Duration, Instant, sleep_until},
};

use crate::{
    ffmpeg::{
        EncodeSummary, EncoderBackend, EncoderOutput, StreamedEncoderHandle, VideoSpec,
        encode_output_args,
    },
    ivf::{MAX_CODEC_PAYLOAD, SizeStats},
};

pub const WIDTH: usize = 640;
pub const HEIGHT: usize = 360;
pub const CELL: usize = 16;

#[derive(Clone)]
pub struct SourceTimes(Arc<[OnceLock<Instant>]>);

impl SourceTimes {
    pub fn at(&self, seq: u32) -> Result<Instant> {
        self.0
            .get(seq as usize)
            .and_then(OnceLock::get)
            .copied()
            .context("no source timestamp for frame ID")
    }
}

pub struct InputClock {
    pub start: oneshot::Sender<Instant>,
    pub times: SourceTimes,
    pub force_keyframe: Option<Arc<std::sync::atomic::AtomicBool>>,
}

/// Exercise the same filter graph and encoder as a measured run. An encoder
/// being listed by FFmpeg does not guarantee a compatible device is present.
pub async fn sample(
    spec: VideoSpec,
    backend: EncoderBackend,
    native_detail: bool,
) -> Result<(IvfHeader, IvfFrame)> {
    let mut handle = prepare(1, spec, 1, backend, native_detail)?;
    handle
        .clocked
        .take()
        .context("missing source clock")?
        .start
        .send(Instant::now())
        .map_err(|_| anyhow::anyhow!("encoder closed before startup"))?;
    let output = handle.rx.recv().await.context("no sample frame")??;
    handle.summary_rx.await??;
    Ok((handle.header, output.frame))
}

struct Scene {
    background: Vec<u8>,
    frame: Vec<u8>,
    track: u8,
}

pub(crate) fn marker_word(track: u8, seq: u16) -> u32 {
    let [hi, lo] = seq.to_be_bytes();
    let tag = 0xa0 | track;
    u32::from_be_bytes([tag, hi, lo, tag ^ hi ^ lo ^ 0x5a])
}

fn paint_marker(frame: &mut [u8], stride: usize, track: u8, seq: u32) {
    let id = marker_word(track, seq as u16);
    let (first, rest) = frame.split_at_mut(stride);
    for (index, cell) in first[..32 * CELL].chunks_exact_mut(CELL).enumerate() {
        cell.fill(if id & (1 << (31 - index)) == 0 {
            32
        } else {
            224
        });
    }
    for row in rest.chunks_exact_mut(stride).take(CELL - 1) {
        row[..32 * CELL].copy_from_slice(&first[..32 * CELL]);
    }
}

/// Recover a checked source ID from the decoded 512×16 luma strip.
pub fn decode_marker(patch: &[u8]) -> Option<(u8, u32)> {
    let width = 32 * CELL;
    if patch.len() != width * CELL {
        return None;
    }
    let mut value = 0u32;
    for cell in 0..32 {
        let mut sum = 0u32;
        // Sample the middle of each cell to tolerate chroma and filter boundaries.
        for row in 6..10 {
            let p = row * width + cell * CELL + 6;
            sum += patch[p..p + 4].iter().map(|p| u32::from(*p)).sum::<u32>();
        }
        if (80 * 16..=176 * 16).contains(&sum) {
            return None;
        }
        value = (value << 1) | u32::from(sum > 176 * 16);
    }
    decode_marker_word(value)
}

/// Check the tag and checksum after sampling all 32 marker cells.
pub(crate) fn decode_marker_word(value: u32) -> Option<(u8, u32)> {
    let [tag, hi, lo, _] = value.to_be_bytes();
    let track = tag & 0x0f;
    let seq = u16::from_be_bytes([hi, lo]);
    (matches!(track, 1 | 2) && value == marker_word(track, seq)).then_some((track, u32::from(seq)))
}

impl Scene {
    fn new(track: u8) -> Self {
        let (width, height) = (WIDTH, HEIGHT);
        let mut background = vec![0; width * height];
        let mut random = 0x93ac_15d0u32 ^ u32::from(track);
        for (i, pixel) in background.iter_mut().enumerate() {
            random ^= random << 13;
            random ^= random >> 17;
            random ^= random << 5;
            let (x, y) = (i % width, i / width);
            let pattern = if track == 1 {
                ((x / 23 + y / 29) % 2) * 94
            } else {
                (x ^ y) % 112
            };
            *pixel = (32 + pattern + (random as usize & 63)) as u8;
        }
        let mut frame = vec![0; width * height * 3 / 2];
        for uv in frame[width * height..].chunks_exact_mut(2) {
            uv.copy_from_slice(if track == 1 { &[96, 152] } else { &[158, 104] });
        }
        Self {
            background,
            frame,
            track,
        }
    }

    fn render(&mut self, seq: u32) -> &[u8] {
        let (w, h) = (WIDTH, HEIGHT);
        let x = seq as usize * (3 + usize::from(self.track)) % w;
        let y = seq as usize * usize::from(self.track) % h;
        for (row, dest) in self.frame[..w * h].chunks_exact_mut(w).enumerate() {
            let src_y = (row + y) % h * w;
            let src = &self.background[src_y..src_y + w];
            dest[..w - x].copy_from_slice(&src[x..]);
            dest[w - x..].copy_from_slice(&src[..x]);
        }
        paint_marker(&mut self.frame, w, self.track, seq);
        &self.frame
    }
}

pub fn prepare(
    track: u8,
    spec: VideoSpec,
    total: u32,
    backend: EncoderBackend,
    native_detail: bool,
) -> Result<StreamedEncoderHandle> {
    ensure!(total <= u32::from(u16::MAX), "pixel marker ID overflow");
    let mut encoder = Command::new("ffmpeg");
    let (input_width, input_height, format) = if native_detail {
        (32 * CELL, CELL, "gray")
    } else {
        (WIDTH, HEIGHT, "nv12")
    };
    let filter = if backend == EncoderBackend::Av1Nvenc {
        encoder.args([
            "-init_hw_device",
            "cuda=noise:0,primary_ctx=1",
            "-filter_hw_device",
            "noise",
        ]);
        format!(
            "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709,hwupload,scale_cuda={}:{}:interp_algo=nearest:format=nv12",
            spec.width, spec.height
        )
    } else {
        format!("scale={}:{}:flags=neighbor", spec.width, spec.height)
    };
    encoder.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
    if native_detail {
        // Hold one full-resolution texture in the source process. Move it at
        // the output rate; a fresh ID from Rust gates each composed picture.
        let pattern = if track == 1 {
            "testsrc2"
        } else {
            "smptehdbars"
        };
        let background = format!(
            "{pattern}=size={}x{}:rate={},noise=alls=30:all_seed={},trim=end_frame=1,loop=loop=-1:size=1:start=0,setpts=N/({}*TB),scroll=horizontal=0.002:vertical=0.003",
            spec.width,
            spec.height,
            spec.fps,
            1000 + u32::from(track),
            spec.fps
        );
        encoder.args(["-f", "lavfi", "-i", &background]);
    }
    encoder.args([
        "-probesize",
        "32",
        "-analyzeduration",
        "0",
        "-fpsprobesize",
        "0",
        "-f",
        "rawvideo",
        "-pixel_format",
        format,
        "-video_size",
        &format!("{input_width}x{input_height}"),
        "-framerate",
        &spec.fps.to_string(),
        "-i",
        "pipe:0",
    ]);
    if native_detail {
        let marker_w = (32 * CELL * usize::from(spec.width) / WIDTH) & !1;
        let marker_h = (CELL * usize::from(spec.height) / HEIGHT) & !1;
        let output = if backend == EncoderBackend::Av1Nvenc {
            ",format=nv12,setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709,hwupload"
        } else {
            ""
        };
        let graph = format!(
            "[1:v]crop=512:16:0:0,scale={marker_w}:{marker_h}:flags=neighbor[mark];[0:v][mark]overlay=0:0:shortest=1:repeatlast=0{output}[out]"
        );
        encoder.args([
            "-filter_complex_threads",
            "4",
            "-filter_complex",
            &graph,
            "-map",
            "[out]",
        ]);
    } else {
        encoder.args(["-vf", &filter]);
    }
    encoder.args(["-fps_mode", "passthrough", "-flush_packets", "1"]);
    if backend == EncoderBackend::Av1Nvenc {
        encoder.args(["-delay", "0", "-pix_fmt", "cuda"]);
    }
    let mut child = encoder
        .args(encode_output_args(
            spec,
            total,
            backend,
            "pipe:1",
            (1000 * spec.mbps).div_ceil(spec.fps),
        ))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child.stdin.take().context("encoder stdin")?;
    let mut stdout = child.stdout.take().context("encoder stdout")?;
    let stderr = child.stderr.take().context("encoder stderr")?;
    let (tx, rx) = mpsc::channel(1);
    let (summary_tx, summary_rx) = oneshot::channel();
    let (start_tx, start_rx) = oneshot::channel::<Instant>();
    let times = SourceTimes((0..total).map(|_| OnceLock::new()).collect());
    let source = times.clone();
    let header = IvfHeader {
        width: spec.width,
        height: spec.height,
        fps_num: spec.fps,
        fps_den: 1,
        frame_count: total,
    };

    let worker = tokio::spawn(async move {
        let run = async {
            let mut scene = if native_detail {
                None
            } else {
                Some(tokio::task::spawn_blocking(move || Scene::new(track)).await?)
            };
            let mut strip = [0u8; 32 * CELL * CELL];
            let start = start_rx.await?;
            let feed = async {
                for seq in 0..total {
                    sleep_until(
                        start
                            + Duration::from_nanos(
                                u64::from(seq) * 1_000_000_000 / u64::from(spec.fps),
                            ),
                    )
                    .await;
                    let frame = if let Some(scene) = &mut scene {
                        scene.render(seq)
                    } else {
                        paint_marker(&mut strip, 32 * CELL, track, seq);
                        &strip
                    };
                    source.0[seq as usize]
                        .set(Instant::now())
                        .expect("unique source ID");
                    stdin.write_all(frame).await?;
                }
                drop(stdin);
                anyhow::Ok(())
            };
            let read = async {
                let mut buf = [0; av1::IVF_HEADER_LEN];
                stdout.read_exact(&mut buf).await?;
                let actual = IvfHeader::parse(&buf)?;
                ensure!(
                    (actual.width, actual.height) == (spec.width, spec.height)
                        && u64::from(actual.fps_num)
                            == u64::from(spec.fps) * u64::from(actual.fps_den),
                    "clocked encoder changed format"
                );
                let mut sizes = Vec::with_capacity(total as usize);
                let mut keys = Vec::new();
                for seq in 0..total {
                    let mut hdr = [0; av1::IVF_FRAME_HEADER_LEN];
                    stdout.read_exact(&mut hdr).await?;
                    let (size, pts) = av1::ivf_frame_header(&hdr);
                    ensure!(
                        pts == u64::from(seq) && (1..=MAX_CODEC_PAYLOAD).contains(&size),
                        "unexpected encoded frame at ID {seq}: PTS {pts}, {size} bytes"
                    );
                    let mut payload = vec![0; size];
                    stdout.read_exact(&mut payload).await?;
                    let ready = std::time::Instant::now();
                    let info = av1::analyze_av1_temporal_unit(&payload);
                    if info.is_keyframe && keys.len() < 16 {
                        keys.push(seq as usize);
                    }
                    sizes.push((size, info.is_keyframe));
                    let frame = IvfFrame {
                        pts,
                        payload: Bytes::from(payload),
                        is_keyframe: info.is_keyframe,
                        has_sequence_header: info.has_sequence_header,
                    };
                    tx.send(Ok(EncoderOutput { ready, frame }))
                        .await
                        .map_err(|_| anyhow::anyhow!("publisher closed"))?;
                }
                let mut extra = [0];
                ensure!(
                    stdout.read(&mut extra).await? == 0,
                    "encoder emitted more frames than the source"
                );
                anyhow::Ok((SizeStats::from_samples(&sizes), keys))
            };
            let (_, (size_stats, keyframe_indices_sample)) = tokio::try_join!(feed, read)?;
            let elapsed = start.elapsed().as_secs_f64();
            Ok(EncodeSummary {
                native: None,
                track,
                fixture: if native_detail {
                    format!(
                        "clocked_native_{}x{}_moving_texture_track_{track}",
                        spec.width, spec.height
                    )
                } else {
                    format!("clocked_{input_width}x{input_height}_numbered_sdr_track_{track}")
                },
                encoder: backend.name().into(),
                hardware_encoded: backend.is_hardware(),
                width: spec.width,
                height: spec.height,
                fps: spec.fps,
                encoded_frames: total as usize,
                keyframe_indices_sample,
                encode_duration_ms: elapsed * 1000.0,
                encode_fps: f64::from(total) / elapsed,
                achieved_mbps: size_stats.total_bytes as f64 * 8.0 * f64::from(spec.fps)
                    / f64::from(total)
                    / 1e6,
                size_stats,
            })
        };
        let logs = tokio::spawn(async move {
            let mut bytes = Vec::new();
            let _ = stderr.take(16_384).read_to_end(&mut bytes).await;
            String::from_utf8_lossy(&bytes).into_owned()
        });
        let result: Result<_> = tokio::select! {
            result = run => result,
            _ = tx.closed() => Err(anyhow::anyhow!("publisher closed")),
        };
        if result.is_err() {
            let _ = child.start_kill();
        }
        let status = child.wait().await;
        let diagnostics = logs.await.unwrap_or_default();
        let result = result
            .and_then(|summary| {
                ensure!(status?.success(), "clocked encoder exited unsuccessfully");
                Ok(summary)
            })
            .with_context(|| format!("clocked encoder track {track}: {diagnostics}"));
        if let Err(error) = &result {
            let _ = tx.send(Err(anyhow::anyhow!("{error:#}"))).await;
        }
        let _ = summary_tx.send(result);
    });
    Ok(StreamedEncoderHandle {
        worker: Some(worker),
        header,
        backend,
        clocked: Some(InputClock {
            start: start_tx,
            times,
            force_keyframe: None,
        }),
        rx,
        summary_rx,
    })
}

#[cfg(all(windows, feature = "native-nvidia"))]
pub fn prepare_native(track: u8, spec: VideoSpec, total: u32) -> Result<StreamedEncoderHandle> {
    use crate::{ffmpeg::NativeEncodeStats, ivf::percentile_u64, native_scene::NativeScene};
    use noise_relay::native_video::encoder::{Encoder, EncoderConfig};
    use std::sync::atomic::{AtomicBool, Ordering};
    ensure!(total <= u32::from(u16::MAX), "pixel marker ID overflow");
    let times = SourceTimes((0..total).map(|_| OnceLock::new()).collect());
    let source = times.clone();
    let requested = Arc::new(AtomicBool::new(false));
    let force_keyframe = requested.clone();
    let (start_tx, start_rx) = oneshot::channel::<Instant>();
    let (tx, rx) = mpsc::channel(1);
    let (summary_tx, summary_rx) = oneshot::channel();
    let worker = tokio::task::spawn_blocking(move || {
        let run = || -> Result<EncodeSummary> {
            let mut encoder = Encoder::new(EncoderConfig {
                width: spec.width.into(),
                height: spec.height.into(),
                fps: spec.fps,
                kbps: spec.mbps * 1000,
                gop: spec.gop,
            })?;
            let scene = NativeScene::new(track, spec.width.into(), spec.height.into())?;
            let ready = Instant::now();
            let start = start_rx.blocking_recv()?;
            let mut sizes = Vec::with_capacity(total as usize);
            let mut queue_times = Vec::with_capacity(total as usize);
            let mut encode_times = Vec::with_capacity(total as usize);
            let mut keys = Vec::new();
            let mut forced = 0;
            let cadence =
                scene.capture(start.into_std(), spec.fps, total, |seq, ready, _, image| {
                    source.0[seq as usize]
                        .set(Instant::from_std(ready))
                        .expect("unique source ID");
                    let force = requested.swap(false, Ordering::AcqRel);
                    let encoding = std::time::Instant::now();
                    queue_times.push(encoding.duration_since(ready).as_micros() as u64);
                    let payload = encoder.encode(image, force)?;
                    let completed = std::time::Instant::now();
                    encode_times.push(completed.duration_since(encoding).as_micros() as u64);
                    let info = av1::analyze_av1_temporal_unit(&payload);
                    ensure!(
                        payload.len() <= MAX_CODEC_PAYLOAD,
                        "native encoder exceeded frame budget"
                    );
                    ensure!(
                        !force || (info.is_keyframe && info.has_sequence_header),
                        "requested AV1 keyframe missing"
                    );
                    forced += u32::from(force);
                    if info.is_keyframe && keys.len() < 16 {
                        keys.push(seq as usize);
                    }
                    sizes.push((payload.len(), info.is_keyframe));
                    let frame = IvfFrame {
                        pts: seq.into(),
                        payload,
                        is_keyframe: info.is_keyframe,
                        has_sequence_header: info.has_sequence_header,
                    };
                    tx.blocking_send(Ok(EncoderOutput {
                        frame,
                        ready: completed,
                    }))
                    .map_err(|_| anyhow::anyhow!("publisher closed"))?;
                    Ok(())
                })?;
            let elapsed = start.elapsed().as_secs_f64();
            let size_stats = SizeStats::from_samples(&sizes);
            encode_times.sort_unstable();
            queue_times.sort_unstable();
            Ok(EncodeSummary {
                track,
                native: Some(NativeEncodeStats {
                    ready_offset_us: if ready >= start {
                        ready.duration_since(start).as_micros() as i64
                    } else {
                        -(start.duration_since(ready).as_micros() as i64)
                    },
                    forced_keyframes: forced,
                    render_p95_us: cadence.render_p95_us,
                    source: cadence,
                    source_queue_p95_us: percentile_u64(&queue_times, 95),
                    encode_p95_us: percentile_u64(&encode_times, 95),
                }),
                fixture: format!(
                    "native_{}x{}_moving_nv12_track_{track}",
                    spec.width, spec.height
                ),
                encoder: "native_nvenc".into(),
                hardware_encoded: true,
                width: spec.width,
                height: spec.height,
                fps: spec.fps,
                encoded_frames: total as usize,
                keyframe_indices_sample: keys,
                encode_duration_ms: elapsed * 1000.0,
                encode_fps: f64::from(total) / elapsed,
                achieved_mbps: size_stats.total_bytes as f64 * 8.0 * f64::from(spec.fps)
                    / f64::from(total)
                    / 1e6,
                size_stats,
            })
        };
        let result = run();
        if let Err(err) = &result {
            let _ = tx.blocking_send(Err(anyhow::anyhow!(
                "native encoder track {track}: {err:#}"
            )));
        }
        let _ = summary_tx.send(result);
    });
    Ok(StreamedEncoderHandle {
        worker: Some(worker),
        header: IvfHeader {
            width: spec.width,
            height: spec.height,
            fps_num: spec.fps,
            fps_den: 1,
            frame_count: total,
        },
        backend: EncoderBackend::Av1Nvenc,
        clocked: Some(InputClock {
            start: start_tx,
            times,
            force_keyframe: Some(force_keyframe),
        }),
        rx,
        summary_rx,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_render_carries_its_own_track_and_sequence() {
        for track in [1, 2] {
            let mut scene = Scene::new(track);
            for seq in [0, 1, 17, 256, 18000] {
                let image = scene.render(seq);
                let mut bits = 0u32;
                for cell in 0..32 {
                    bits = (bits << 1) | u32::from(image[WIDTH * 8 + cell * CELL + 8] > 128);
                }
                assert_eq!(bits, marker_word(track, seq as u16));
                let mut patch: Vec<_> = image
                    .chunks_exact(WIDTH)
                    .take(CELL)
                    .flat_map(|row| row[..32 * CELL].iter().copied())
                    .collect();
                assert_eq!(decode_marker(&patch), Some((track, seq)));
                for row in patch.chunks_exact_mut(32 * CELL) {
                    for sample in &mut row[31 * CELL..] {
                        *sample = 255 - *sample;
                    }
                }
                assert_eq!(decode_marker(&patch), None);
            }
        }
    }

    #[test]
    fn ambiguous_and_short_markers_are_rejected() {
        assert_eq!(decode_marker(&vec![128; 32 * CELL * CELL]), None);
        assert_eq!(decode_marker(&[0; 87]), None);
    }
}
