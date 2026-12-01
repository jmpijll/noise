//! Safe, bounded `std::process` wrapper around FFmpeg and FFprobe for
//! synthetic SDR high-motion AV1 IVF fixture encoding and decode verification.

use std::{
    collections::HashSet,
    fs::File,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Serialize;

use crate::ivf::{IvfFrame, IvfHeader, MAX_CODEC_PAYLOAD, SizeStats};

/// Hard cap per temporary IVF file (512 MiB) to keep disk usage bounded.
pub const MAX_FIXTURE_FILE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_STDERR_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EncoderChoice {
    Auto,
    Nvenc,
    SvtAv1,
    Aom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DecoderChoice {
    Auto,
    Cuvid,
    D3d11va,
    Dav1d,
    Av1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct VideoSpec {
    pub width: u16,
    pub height: u16,
    pub fps: u32,
    pub mbps: u32,
    pub gop: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderBackend {
    Av1Nvenc,
    LibSvtAv1,
    LibAomAv1,
}

impl EncoderBackend {
    pub fn name(self) -> &'static str {
        match self {
            Self::Av1Nvenc => "av1_nvenc",
            Self::LibSvtAv1 => "libsvtav1",
            Self::LibAomAv1 => "libaom-av1",
        }
    }

    pub fn is_hardware(self) -> bool {
        matches!(self, Self::Av1Nvenc)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecoderBackend {
    Av1Cuvid,
    D3d11va,
    LibDav1d,
    NativeAv1,
}

impl DecoderBackend {
    pub fn name(self) -> &'static str {
        match self {
            Self::Av1Cuvid => "av1_cuvid",
            Self::D3d11va => "d3d11va+av1",
            Self::LibDav1d => "libdav1d",
            Self::NativeAv1 => "av1",
        }
    }

    pub fn is_hardware(self) -> bool {
        matches!(self, Self::Av1Cuvid | Self::D3d11va)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolVersions {
    pub ffmpeg: String,
    pub ffprobe: String,
}

/// Ensures child processes are always terminated and reaped on drop.
pub struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn take(&mut self) -> Option<Child> {
        self.child.take()
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn read_bounded(mut reader: impl Read, limit: usize) -> String {
    let mut buf = Vec::new();
    let _ = reader.by_ref().take(limit as u64).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).trim().to_string()
}

pub fn check_tools() -> Result<ToolVersions> {
    let ffmpeg_out = Command::new("ffmpeg")
        .args(["-hide_banner", "-version"])
        .stdin(Stdio::null())
        .output()
        .context("failed to execute ffmpeg (ensure ffmpeg is on PATH)")?;
    ensure!(ffmpeg_out.status.success(), "ffmpeg -version failed");
    let ffmpeg_line = String::from_utf8_lossy(&ffmpeg_out.stdout)
        .lines()
        .next()
        .unwrap_or("ffmpeg")
        .trim()
        .to_string();

    let ffprobe_out = Command::new("ffprobe")
        .args(["-hide_banner", "-version"])
        .stdin(Stdio::null())
        .output()
        .context("failed to execute ffprobe (ensure ffprobe is on PATH)")?;
    ensure!(ffprobe_out.status.success(), "ffprobe -version failed");
    let ffprobe_line = String::from_utf8_lossy(&ffprobe_out.stdout)
        .lines()
        .next()
        .unwrap_or("ffprobe")
        .trim()
        .to_string();

    Ok(ToolVersions {
        ffmpeg: ffmpeg_line,
        ffprobe: ffprobe_line,
    })
}

fn query_ffmpeg_list(flag: &str) -> Result<String> {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", flag])
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("failed to run ffmpeg {flag}"))?;
    ensure!(out.status.success(), "ffmpeg {flag} failed");
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn available_encoders(choice: EncoderChoice) -> Result<Vec<EncoderBackend>> {
    let list = query_ffmpeg_list("-encoders")?;
    let has = |token: &str| {
        list.lines()
            .any(|line| line.split_whitespace().nth(1) == Some(token))
    };
    let candidates: &[EncoderBackend] = match choice {
        EncoderChoice::Auto => &[
            EncoderBackend::Av1Nvenc,
            EncoderBackend::LibSvtAv1,
            EncoderBackend::LibAomAv1,
        ],
        EncoderChoice::Nvenc => &[EncoderBackend::Av1Nvenc],
        EncoderChoice::SvtAv1 => &[EncoderBackend::LibSvtAv1],
        EncoderChoice::Aom => &[EncoderBackend::LibAomAv1],
    };
    let found: Vec<_> = candidates
        .iter()
        .copied()
        .filter(|b| has(b.name()))
        .collect();
    ensure!(
        !found.is_empty(),
        "no matching AV1 encoder available in ffmpeg for choice {choice:?}"
    );
    Ok(found)
}

pub fn available_decoders(choice: DecoderChoice) -> Result<Vec<DecoderBackend>> {
    let dec_list = query_ffmpeg_list("-decoders")?;
    let hw_list = query_ffmpeg_list("-hwaccels")?;
    let has_dec = |token: &str| {
        dec_list
            .lines()
            .any(|line| line.split_whitespace().nth(1) == Some(token))
    };
    let has_hw = |token: &str| hw_list.lines().any(|line| line.trim() == token);

    let candidates: &[DecoderBackend] = match choice {
        DecoderChoice::Auto => &[
            DecoderBackend::Av1Cuvid,
            DecoderBackend::D3d11va,
            DecoderBackend::LibDav1d,
            DecoderBackend::NativeAv1,
        ],
        DecoderChoice::Cuvid => &[DecoderBackend::Av1Cuvid],
        DecoderChoice::D3d11va => &[DecoderBackend::D3d11va],
        DecoderChoice::Dav1d => &[DecoderBackend::LibDav1d],
        DecoderChoice::Av1 => &[DecoderBackend::NativeAv1],
    };
    let found: Vec<_> = candidates
        .iter()
        .copied()
        .filter(|b| match b {
            DecoderBackend::Av1Cuvid => has_dec("av1_cuvid"),
            DecoderBackend::D3d11va => has_hw("d3d11va") && has_dec("av1"),
            DecoderBackend::LibDav1d => has_dec("libdav1d"),
            DecoderBackend::NativeAv1 => has_dec("av1"),
        })
        .collect();
    ensure!(
        !found.is_empty(),
        "no matching AV1 decoder available in ffmpeg for choice {choice:?}"
    );
    Ok(found)
}

pub fn fixture_label(track: u8) -> &'static str {
    match track {
        1 => "sdr_high_motion_testsrc2",
        2 => "sdr_high_motion_smpte_scroll",
        _ => "unknown",
    }
}

/// Deterministic, visually distinct SDR BT.709 high-motion lavfi source per track.
/// Generates at half-scale for >1080p before nearest-neighbor upscale so CPU filter
/// generation stays faster than 120 Hz while preserving crisp 4K high-motion edges.
fn build_filtergraph(track: u8, spec: VideoSpec) -> Result<String> {
    let (gen_w, gen_h, needs_scale) = if spec.width > 1920 || spec.height > 1080 {
        let w = (spec.width / 2).max(320) & !1;
        let h = (spec.height / 2).max(240) & !1;
        (w, h, true)
    } else {
        (spec.width, spec.height, false)
    };
    let base = match track {
        1 => format!(
            "testsrc2=size={gen_w}x{gen_h}:rate={fps},noise=alls=20:allf=t+u:all_seed=1001",
            fps = spec.fps
        ),
        2 => format!(
            "smptehdbars=size={gen_w}x{gen_h}:rate={fps},scroll=horizontal=0.017:vertical=0.011,noise=alls=22:allf=t+u:all_seed=2002",
            fps = spec.fps
        ),
        _ => bail!("unsupported track {track}"),
    };
    if needs_scale {
        Ok(format!(
            "{base},scale={w}:{h}:flags=neighbor",
            w = spec.width,
            h = spec.height
        ))
    } else {
        Ok(base)
    }
}

fn build_encode_args(
    track: u8,
    spec: VideoSpec,
    frames: u32,
    backend: EncoderBackend,
    output: &str,
) -> Result<Vec<String>> {
    let filter = build_filtergraph(track, spec)?;
    let mut args = vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-nostdin".into(),
    ];
    if output != "pipe:1" {
        args.push("-y".into());
    }
    args.extend(["-f".into(), "lavfi".into(), "-i".into(), filter]);
    if backend == EncoderBackend::Av1Nvenc {
        args.extend(["-pix_fmt".into(), "nv12".into()]);
    }
    args.extend(encode_output_args(
        spec,
        frames,
        backend,
        output,
        (spec.mbps * 40).clamp(500, 4000),
    ));
    Ok(args)
}

pub fn encode_output_args(
    spec: VideoSpec,
    frames: u32,
    backend: EncoderBackend,
    output: &str,
    buffer_kbits: u32,
) -> Vec<String> {
    let mut args = vec![
        "-frames:v".into(),
        frames.to_string(),
        "-color_primaries".into(),
        "bt709".into(),
        "-color_trc".into(),
        "bt709".into(),
        "-colorspace".into(),
        "bt709".into(),
    ];
    match backend {
        EncoderBackend::Av1Nvenc => {
            args.extend([
                "-c:v".into(),
                "av1_nvenc".into(),
                "-preset".into(),
                "p1".into(),
                "-tune".into(),
                "ull".into(),
                "-rc".into(),
                "cbr".into(),
                "-b:v".into(),
                format!("{}M", spec.mbps),
                "-maxrate".into(),
                format!("{}M", spec.mbps),
                "-bufsize".into(),
                format!("{buffer_kbits}k"),
                "-g".into(),
                spec.gop.to_string(),
                "-bf".into(),
                "0".into(),
                "-zerolatency".into(),
                "1".into(),
                "-forced-idr".into(),
                "1".into(),
            ]);
        }
        EncoderBackend::LibSvtAv1 => {
            args.extend([
                "-pix_fmt".into(),
                "yuv420p".into(),
                "-c:v".into(),
                "libsvtav1".into(),
                "-preset".into(),
                "10".into(),
                "-b:v".into(),
                format!("{}M", spec.mbps),
                "-maxrate".into(),
                format!("{}M", spec.mbps),
                "-bufsize".into(),
                format!("{buffer_kbits}k"),
                "-g".into(),
                spec.gop.to_string(),
                "-svtav1-params".into(),
                "rc=2:pred-struct=1:lp=4".into(),
            ]);
        }
        EncoderBackend::LibAomAv1 => {
            args.extend([
                "-pix_fmt".into(),
                "yuv420p".into(),
                "-c:v".into(),
                "libaom-av1".into(),
                "-usage".into(),
                "realtime".into(),
                "-cpu-used".into(),
                "8".into(),
                "-b:v".into(),
                format!("{}M", spec.mbps),
                "-maxrate".into(),
                format!("{}M", spec.mbps),
                "-bufsize".into(),
                format!("{buffer_kbits}k"),
                "-g".into(),
                spec.gop.to_string(),
            ]);
        }
    }
    args.extend(["-f".into(), "ivf".into(), output.into()]);
    args
}

#[derive(Debug, Clone, Serialize)]
pub struct EncodeSummary {
    pub track: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeEncodeStats>,
    pub fixture: String,
    pub encoder: String,
    pub hardware_encoded: bool,
    pub width: u16,
    pub height: u16,
    pub fps: u32,
    pub encoded_frames: usize,
    pub keyframe_indices_sample: Vec<usize>,
    pub encode_duration_ms: f64,
    pub encode_fps: f64,
    pub achieved_mbps: f64,
    pub size_stats: SizeStats,
}

#[derive(Debug, Clone, Serialize)]
pub struct NativeEncodeStats {
    pub ready_offset_us: i64,
    pub forced_keyframes: u32,
    pub render_p95_us: Option<u64>,
    pub source_queue_p95_us: Option<u64>,
    pub encode_p95_us: Option<u64>,
    pub source: SourceCadence,
}

/// Intervals use the moment the full synthetic surface became available.
/// The first picture has no preceding frame and is excluded from intervals.
#[derive(Debug, Clone, Serialize)]
pub struct SourceCadence {
    pub frames: u32,
    pub frame_intervals: usize,
    pub frame_interval_p99_us: Option<u64>,
    pub frame_interval_max_us: Option<u64>,
    pub render_p95_us: Option<u64>,
    pub render_p99_us: Option<u64>,
}

pub struct PreEncodedFixture {
    pub header: IvfHeader,
    pub frames: Arc<Vec<IvfFrame>>,
    pub summary: EncodeSummary,
}

/// Offline pre-encode of a synthetic fixture into a bounded temporary IVF file,
/// then parses all frames into memory and validates keyframe/OBU structure.
pub fn preencode_fixture(
    track: u8,
    spec: VideoSpec,
    frames_to_encode: u32,
    backends: &[EncoderBackend],
    temp_dir: &Path,
) -> Result<PreEncodedFixture> {
    let out_path = temp_dir.join(format!("fixture_track_{track}.ivf"));
    let out_str = out_path
        .to_str()
        .context("temporary IVF path is not valid UTF-8")?
        .to_string();

    let mut last_err = None;
    let mut chosen = None;
    let mut encode_elapsed = Duration::ZERO;

    for &backend in backends {
        let args = build_encode_args(track, spec, frames_to_encode, backend, &out_str)?;
        let started = Instant::now();
        let child = Command::new("ffmpeg")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("failed to spawn ffmpeg encoder {}", backend.name()))?;
        let mut guard = ChildGuard::new(child);
        let mut child = guard.take().unwrap();
        let stderr_text = child
            .stderr
            .take()
            .map(|s| read_bounded(s, MAX_STDERR_BYTES))
            .unwrap_or_default();
        let status = child.wait()?;
        if status.success() {
            encode_elapsed = started.elapsed();
            chosen = Some(backend);
            break;
        }
        let _ = std::fs::remove_file(&out_path);
        last_err = Some(anyhow!(
            "encoder {} exited with {}: {}",
            backend.name(),
            status,
            stderr_text
        ));
    }

    let backend = chosen.ok_or_else(|| {
        last_err.unwrap_or_else(|| anyhow!("no AV1 encoder succeeded for track {track}"))
    })?;

    let meta = std::fs::metadata(&out_path)?;
    ensure!(
        meta.len() > 0 && meta.len() <= MAX_FIXTURE_FILE_BYTES,
        "encoded fixture file size {} exceeds bound {}",
        meta.len(),
        MAX_FIXTURE_FILE_BYTES
    );

    let file = File::open(&out_path)?;
    let mut reader = BufReader::new(file);
    let header = IvfHeader::read(&mut reader)?;
    ensure!(
        header.width == spec.width && header.height == spec.height,
        "IVF dimensions {}x{} do not match requested {}x{}",
        header.width,
        header.height,
        spec.width,
        spec.height
    );

    let mut frames = Vec::with_capacity(frames_to_encode as usize);
    let mut size_samples = Vec::with_capacity(frames_to_encode as usize);
    let mut kf_indices = Vec::new();
    while let Some(frame) = IvfFrame::read_next(&mut reader, MAX_CODEC_PAYLOAD)? {
        if frame.is_keyframe && kf_indices.len() < 16 {
            kf_indices.push(frames.len());
        }
        size_samples.push((frame.payload.len(), frame.is_keyframe));
        frames.push(frame);
        ensure!(
            frames.len() <= frames_to_encode as usize + 4,
            "encoder produced unexpectedly many frames"
        );
    }
    ensure!(
        frames.len() == frames_to_encode as usize,
        "track {track}: expected {frames_to_encode} encoded frames, got {}",
        frames.len()
    );
    ensure!(
        frames.first().is_some_and(|f| f.is_keyframe),
        "track {track}: frame 0 must be an AV1 keyframe"
    );

    // Fixture frames are now in memory; remove temporary fixture file immediately to stay lean.
    let _ = std::fs::remove_file(&out_path);

    let size_stats = SizeStats::from_samples(&size_samples);
    let encode_ms = encode_elapsed.as_secs_f64() * 1000.0;
    let encode_fps = if encode_elapsed.as_secs_f64() > 0.0 {
        frames.len() as f64 / encode_elapsed.as_secs_f64()
    } else {
        0.0
    };
    let duration_secs = frames.len() as f64 / f64::from(spec.fps);
    let achieved_mbps = if duration_secs > 0.0 {
        size_stats.total_bytes as f64 * 8.0 / duration_secs / 1_000_000.0
    } else {
        0.0
    };

    let summary = EncodeSummary {
        native: None,
        track,
        fixture: fixture_label(track).into(),
        encoder: backend.name().into(),
        hardware_encoded: backend.is_hardware(),
        width: header.width,
        height: header.height,
        fps: spec.fps,
        encoded_frames: frames.len(),
        keyframe_indices_sample: kf_indices,
        encode_duration_ms: encode_ms,
        encode_fps,
        achieved_mbps,
        size_stats,
    };

    Ok(PreEncodedFixture {
        header,
        frames: Arc::new(frames),
        summary,
    })
}

pub struct StreamedEncoderHandle {
    pub worker: Option<tokio::task::JoinHandle<()>>,
    pub header: IvfHeader,
    pub backend: EncoderBackend,
    pub clocked: Option<crate::clocked::InputClock>,
    pub rx: tokio::sync::mpsc::Receiver<Result<EncoderOutput>>,
    pub summary_rx: tokio::sync::oneshot::Receiver<Result<EncodeSummary>>,
}

pub struct EncoderOutput {
    pub frame: IvfFrame,
    /// When the reader finished receiving this whole frame from FFmpeg.
    pub ready: Instant,
}

/// Spawns a live FFmpeg encoder writing IVF AV1 frames directly to stdout.
/// Reads frames on a dedicated OS thread into a bounded channel so the async
/// QUIC publisher transmits real frames as they are encoded.
pub fn spawn_streamed_encoder(
    track: u8,
    spec: VideoSpec,
    total_frames: u32,
    backends: &[EncoderBackend],
) -> Result<StreamedEncoderHandle> {
    let mut last_err = None;
    for &backend in backends {
        let args = build_encode_args(track, spec, total_frames, backend, "pipe:1")?;
        let started = Instant::now();
        let mut child = Command::new("ffmpeg")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("failed to spawn streamed encoder {}", backend.name()))?;
        let stdout = child
            .stdout
            .take()
            .context("missing stdout pipe on streamed encoder")?;
        let stderr = child.stderr.take();
        let mut reader = BufReader::new(stdout);

        match IvfHeader::read(&mut reader) {
            Ok(header) => {
                // A completed frame waiting in this queue is already ageing before
                // the publisher's scheduled transport clock starts.
                let (tx, rx) = tokio::sync::mpsc::channel(1);
                let (summary_tx, summary_rx) = tokio::sync::oneshot::channel();
                thread::Builder::new()
                    .name(format!("ffmpeg-enc-{track}"))
                    .spawn(move || {
                        let mut guard = ChildGuard::new(child);
                        let stderr_handle = stderr
                            .map(|s| thread::spawn(move || read_bounded(s, MAX_STDERR_BYTES)));
                        let mut size_samples = Vec::with_capacity(total_frames as usize);
                        let mut kf_indices = Vec::new();
                        let mut count = 0usize;
                        let mut stream_err: Option<anyhow::Error> = None;

                        loop {
                            match IvfFrame::read_next(&mut reader, MAX_CODEC_PAYLOAD) {
                                Ok(Some(frame)) => {
                                    let ready = Instant::now();
                                    if frame.is_keyframe && kf_indices.len() < 16 {
                                        kf_indices.push(count);
                                    }
                                    size_samples.push((frame.payload.len(), frame.is_keyframe));
                                    count += 1;
                                    if tx
                                        .blocking_send(Ok(EncoderOutput { frame, ready }))
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                                Ok(None) => break,
                                Err(e) => {
                                    let msg = e.to_string();
                                    stream_err = Some(e);
                                    let _ = tx.blocking_send(Err(anyhow!(msg)));
                                    break;
                                }
                            }
                        }

                        drop(reader);
                        let status = guard.take().and_then(|mut c| {
                            if stream_err.is_some() {
                                let _ = c.kill();
                            }
                            c.wait().ok()
                        });
                        let stderr_text = stderr_handle
                            .and_then(|h| h.join().ok())
                            .unwrap_or_default();
                        let elapsed = started.elapsed();

                        let result = if let Some(err) = stream_err {
                            Err(err)
                        } else if !status.is_some_and(|s| s.success()) {
                            Err(anyhow!(
                                "streamed encoder {} failed: {}",
                                backend.name(),
                                stderr_text
                            ))
                        } else {
                            let size_stats = SizeStats::from_samples(&size_samples);
                            let encode_ms = elapsed.as_secs_f64() * 1000.0;
                            let encode_fps = if elapsed.as_secs_f64() > 0.0 {
                                count as f64 / elapsed.as_secs_f64()
                            } else {
                                0.0
                            };
                            let dur = count as f64 / f64::from(spec.fps);
                            let achieved_mbps = if dur > 0.0 {
                                size_stats.total_bytes as f64 * 8.0 / dur / 1_000_000.0
                            } else {
                                0.0
                            };
                            Ok(EncodeSummary {
                                native: None,
                                track,
                                fixture: fixture_label(track).into(),
                                encoder: backend.name().into(),
                                hardware_encoded: backend.is_hardware(),
                                width: header.width,
                                height: header.height,
                                fps: spec.fps,
                                encoded_frames: count,
                                keyframe_indices_sample: kf_indices,
                                encode_duration_ms: encode_ms,
                                encode_fps,
                                achieved_mbps,
                                size_stats,
                            })
                        };
                        let _ = summary_tx.send(result);
                    })?;

                return Ok(StreamedEncoderHandle {
                    worker: None,
                    header,
                    backend,
                    clocked: None,
                    rx,
                    summary_rx,
                });
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let stderr_text = stderr
                    .map(|s| read_bounded(s, MAX_STDERR_BYTES))
                    .unwrap_or_default();
                last_err = Some(anyhow!(
                    "streamed encoder {} failed before IVF header ({e}): {stderr_text}",
                    backend.name()
                ));
            }
        }
    }

    Err(last_err.unwrap_or_else(|| anyhow!("no streamed AV1 encoder succeeded for track {track}")))
}

#[derive(Debug, Clone, Serialize)]
pub struct DecodeReport {
    pub track: u8,
    pub decode_ok: bool,
    pub decoder: String,
    pub hardware_decoded: bool,
    pub probed_codec: String,
    pub probed_width: u32,
    pub probed_height: u32,
    pub probed_pix_fmt: String,
    pub decoded_frames: u32,
    pub distinct_decoded_frames: u32,
    pub decoded_width: u32,
    pub decoded_height: u32,
    pub decoded_frame_size_bytes: u64,
    pub decode_duration_ms: f64,
    pub decode_fps: f64,
    pub error: Option<String>,
    #[serde(skip)]
    pub frame_hashes: HashSet<String>,
}

pub(super) struct ProbeStreamMeta {
    codec_name: String,
    width: u32,
    height: u32,
    pix_fmt: String,
    pub(super) color_transfer: String,
    pub(super) measured_fps: Option<u32>,
}

// An IVF time base can be 1/90000 for a 30 fps stream. Count frame intervals
// over their timestamp span so the resolution advertised to viewers is usable.
fn measured_fps(packets: &serde_json::Value, time_base: &str) -> Option<u32> {
    let packets = packets.as_array()?;
    let mut timestamps = packets.iter().map(|p| p["pts"].as_i64());
    let first = timestamps.next()??;
    let mut last = first;
    let mut count = 0u128;
    for stamp in timestamps {
        let next = stamp?;
        if next <= last {
            return None;
        }
        last = next;
        count += 1;
    }
    let (num, den) = time_base.split_once('/')?;
    let span =
        u128::from(last.checked_sub(first)?.unsigned_abs()) * num.parse::<u32>().ok()? as u128;
    let intervals = count * den.parse::<u32>().ok()? as u128;
    u32::try_from((intervals + span / 2).checked_div(span)?)
        .ok()
        .filter(|fps| *fps > 0)
}

async fn verification_output(
    mut command: tokio::process::Command,
    stdout_limit: u64,
    budget: Duration,
) -> Result<std::process::Output> {
    use tokio::io::{AsyncRead, AsyncReadExt};
    async fn read_pipe(pipe: impl AsyncRead + Unpin, limit: u64) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        pipe.take(limit + 1).read_to_end(&mut data).await?;
        ensure!(
            data.len() as u64 <= limit,
            "verification process exceeded its output limit"
        );
        Ok(data)
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = child.stdout.take().context("missing verification stdout")?;
    let stderr = child.stderr.take().context("missing verification stderr")?;
    let completed = tokio::time::timeout(budget, async {
        let (stdout, stderr, status) = tokio::try_join!(
            read_pipe(stdout, stdout_limit),
            read_pipe(stderr, MAX_STDERR_BYTES as u64),
            async { Ok::<_, anyhow::Error>(child.wait().await?) },
        )?;
        Ok(std::process::Output {
            status,
            stdout,
            stderr,
        })
    })
    .await
    .context("offline verification process timed out")
    .and_then(|r| r);
    if completed.is_err() {
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
    }
    completed
}

pub(super) async fn probe_ivf(path: &Path) -> Result<ProbeStreamMeta> {
    let path_str = path.to_str().context("IVF path is not valid UTF-8")?;
    let mut command = tokio::process::Command::new("ffprobe");
    command.args([
        "-hide_banner",
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-read_intervals",
        "%+#121",
        "-show_entries",
        "stream=codec_name,width,height,pix_fmt,color_transfer,time_base:packet=pts",
        "-of",
        "json",
        path_str,
    ]);
    let out = verification_output(command, 128 * 1024, Duration::from_secs(15))
        .await
        .context("failed to run ffprobe on received IVF")?;
    ensure!(
        out.status.success(),
        "ffprobe failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    let stream = json["streams"]
        .as_array()
        .and_then(|arr| arr.first())
        .context("ffprobe reported no video stream")?;
    Ok(ProbeStreamMeta {
        measured_fps: measured_fps(&json["packets"], stream["time_base"].as_str().unwrap_or("")),
        codec_name: stream["codec_name"].as_str().unwrap_or("unknown").into(),
        width: stream["width"].as_u64().unwrap_or(0) as u32,
        height: stream["height"].as_u64().unwrap_or(0) as u32,
        pix_fmt: stream["pix_fmt"].as_str().unwrap_or("unknown").into(),
        color_transfer: stream["color_transfer"]
            .as_str()
            .unwrap_or("unknown")
            .into(),
    })
}

fn build_decode_args(backend: DecoderBackend, input_path: &str) -> Vec<String> {
    let mut args = vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-nostdin".into(),
        "-xerror".into(),
    ];
    match backend {
        DecoderBackend::Av1Cuvid => {
            args.extend(["-c:v".into(), "av1_cuvid".into()]);
        }
        DecoderBackend::D3d11va => {
            args.extend(["-hwaccel".into(), "d3d11va".into()]);
        }
        DecoderBackend::LibDav1d => {
            args.extend(["-c:v".into(), "libdav1d".into()]);
        }
        DecoderBackend::NativeAv1 => {
            args.extend(["-c:v".into(), "av1".into()]);
        }
    }
    args.extend([
        "-i".into(),
        input_path.into(),
        "-f".into(),
        "framehash".into(),
        "-fps_mode".into(),
        "passthrough".into(),
        "-hash".into(),
        // The two full-resolution tracks can contribute more than 50 million
        // cross-track pairs per trial. A 32-bit checksum is too short here.
        "murmur3".into(),
        "-".into(),
    ]);
    args
}

struct FramehashResult {
    decoded_frames: u32,
    frame_hashes: HashSet<String>,
    decoded_width: u32,
    decoded_height: u32,
    decoded_frame_size_bytes: u64,
    elapsed: Duration,
}

async fn run_framehash_decode(backend: DecoderBackend, path: &Path) -> Result<FramehashResult> {
    let input_str = path.to_str().context("IVF path is not valid UTF-8")?;
    let args = build_decode_args(backend, input_str);
    let started = Instant::now();
    let mut command = tokio::process::Command::new("ffmpeg");
    command.args(&args);
    let output = verification_output(command, 4 * 1024 * 1024, Duration::from_secs(240))
        .await
        .with_context(|| format!("offline decoder {}", backend.name()))?;
    ensure!(
        output.status.success(),
        "decoder {} exited with {}: {}",
        backend.name(),
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );

    let mut decoded_frames = 0u32;
    let mut frame_hashes = HashSet::new();
    let mut decoded_width = 0u32;
    let mut decoded_height = 0u32;
    let mut decoded_frame_size_bytes = 0u64;

    let reader = output.stdout.as_slice();
    for line in reader.lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(dim_str) = trimmed.strip_prefix("#dimensions 0:") {
            let dim_str = dim_str.trim();
            if let Some((w, h)) = dim_str.split_once('x') {
                decoded_width = w.trim().parse().unwrap_or(0);
                decoded_height = h.trim().parse().unwrap_or(0);
            }
            continue;
        }
        if trimmed.starts_with('#') {
            continue;
        }
        // Format: stream#, dts, pts, duration, size, hash
        let parts: Vec<&str> = trimmed.split(',').map(str::trim).collect();
        ensure!(
            parts.len() == 6
                && parts[5].len() == 32
                && parts[5].bytes().all(|c| c.is_ascii_hexdigit()),
            "invalid 128-bit decoded frame fingerprint"
        );
        decoded_frames += 1;
        if decoded_frame_size_bytes == 0 {
            decoded_frame_size_bytes = parts[4].parse()?;
        }
        frame_hashes.insert(parts[5].to_string());
    }

    let elapsed = started.elapsed();
    ensure!(
        decoded_frames > 0,
        "decoder {} produced 0 decoded frames",
        backend.name()
    );

    Ok(FramehashResult {
        decoded_frames,
        frame_hashes,
        decoded_width,
        decoded_height,
        decoded_frame_size_bytes,
        elapsed,
    })
}

/// Offline decode and verification of a received track IVF bitstream using
/// FFprobe + FFmpeg (preferring hardware decode, with clean fallback).
pub async fn verify_received_ivf(
    track: u8,
    path: PathBuf,
    backends: &[DecoderBackend],
) -> Result<DecodeReport> {
    let meta = probe_ivf(&path).await?;
    ensure!(
        meta.codec_name == "av1",
        "track {track}: expected av1 codec, ffprobe reported {}",
        meta.codec_name
    );

    let mut last_err = None;
    for &backend in backends {
        match run_framehash_decode(backend, &path).await {
            Ok(res) => {
                let ms = res.elapsed.as_secs_f64() * 1000.0;
                let fps = if res.elapsed.as_secs_f64() > 0.0 {
                    f64::from(res.decoded_frames) / res.elapsed.as_secs_f64()
                } else {
                    0.0
                };
                return Ok(DecodeReport {
                    track,
                    decode_ok: true,
                    decoder: backend.name().into(),
                    hardware_decoded: backend.is_hardware(),
                    probed_codec: meta.codec_name,
                    probed_width: meta.width,
                    probed_height: meta.height,
                    probed_pix_fmt: meta.pix_fmt,
                    decoded_frames: res.decoded_frames,
                    distinct_decoded_frames: res.frame_hashes.len() as u32,
                    decoded_width: if res.decoded_width > 0 {
                        res.decoded_width
                    } else {
                        meta.width
                    },
                    decoded_height: if res.decoded_height > 0 {
                        res.decoded_height
                    } else {
                        meta.height
                    },
                    decoded_frame_size_bytes: res.decoded_frame_size_bytes,
                    decode_duration_ms: ms,
                    decode_fps: fps,
                    error: None,
                    frame_hashes: res.frame_hashes,
                });
            }
            Err(e) => {
                last_err = Some(e);
            }
        }
    }

    Ok(DecodeReport {
        track,
        decode_ok: false,
        decoder: backends.first().map_or("none", |b| b.name()).into(),
        hardware_decoded: false,
        probed_codec: meta.codec_name,
        probed_width: meta.width,
        probed_height: meta.height,
        probed_pix_fmt: meta.pix_fmt,
        decoded_frames: 0,
        distinct_decoded_frames: 0,
        decoded_width: meta.width,
        decoded_height: meta.height,
        decoded_frame_size_bytes: 0,
        decode_duration_ms: 0.0,
        decode_fps: 0.0,
        error: Some(
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "decode failed".into()),
        ),
        frame_hashes: HashSet::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::measured_fps;
    use serde_json::json;

    #[test]
    fn frame_rate_uses_timestamp_intervals_in_stream_time_base() {
        let ntsc = json!([{"pts":90000},{"pts":93003},{"pts":96006}]);
        assert_eq!(measured_fps(&ntsc, "1/90000"), Some(30));
        assert_eq!(measured_fps(&json!([{"pts":0}]), "1/90000"), None);
        assert_eq!(measured_fps(&json!([{"pts":2},{"pts":1}]), "1/120"), None);
    }
}
