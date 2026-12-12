//! FFmpeg argv (no shell) and the opt-in capability probe.
use std::{path::PathBuf, process::Stdio, time::Duration};

use anyhow::{Context, Result, ensure};
use tokio::{
    io::AsyncWriteExt,
    process::Command,
    time::{Instant, timeout_at},
};

use super::{Backend, Output};
use crate::av1::SequenceHeader;

const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// Colour properties forwarded verbatim; unspecified stays unspecified.
fn setparams(h: &SequenceHeader) -> String {
    let mut s = format!("setparams=range={}", if h.full_range { "pc" } else { "tv" });
    let primaries = match h.color_primaries {
        1 => Some("bt709"),
        5 => Some("bt470bg"),
        6 => Some("smpte170m"),
        _ => None,
    };
    let transfer = match h.transfer_characteristics {
        1 => Some("bt709"),
        6 => Some("smpte170m"),
        13 => Some("iec61966-2-1"),
        _ => None,
    };
    let matrix = match h.matrix_coefficients {
        1 => Some("bt709"),
        5 => Some("bt470bg"),
        6 => Some("smpte170m"),
        _ => None,
    };
    for (key, value) in [
        ("color_primaries", primaries),
        ("color_trc", transfer),
        ("colorspace", matrix),
    ] {
        if let Some(value) = value {
            use std::fmt::Write;
            let _ = write!(s, ":{key}={value}");
        }
    }
    s
}

/// Input and output IVF use the requested rendition's frame interval as their time base.
pub fn args(backend: &Backend, output: &Output, source: &SequenceHeader) -> Vec<String> {
    let mut a: Vec<String> = [
        "-hide_banner",
        "-nostdin",
        "-loglevel",
        "error",
        // No -fflags nobuffer: it discards the probed first packet (the
        // sequence header). Probe one packet only.
        "-flags",
        "low_delay",
        "-probesize",
        "32",
        "-analyzeduration",
        "0",
    ]
    .map(String::from)
    .to_vec();
    if backend.gpu_decode {
        a.extend(["-hwaccel", "cuda"].map(String::from));
        if backend.gpu_scale {
            a.extend(["-hwaccel_output_format", "cuda"].map(String::from));
        }
        a.extend(["-c:v", "av1"].map(String::from));
    } else {
        a.extend(["-c:v", "libdav1d", "-max_frame_delay", "1"].map(String::from));
    }
    a.extend(
        [
            "-f", "ivf", "-i", "pipe:0", "-map", "0:v:0", "-an", "-sn", "-dn",
        ]
        .map(String::from),
    );
    // Decode every reference. Select the first picture in each occupied time
    // slot so a source pause cannot generate a burst of duplicate pictures.
    let select = "select='isnan(prev_selected_pts)+gt(pts,prev_selected_pts)'";
    let (w, h) = (output.width, output.height);
    let scale = if backend.gpu_scale {
        format!("scale_cuda={w}:{h}")
    } else {
        format!("scale={w}:{h}:flags=bicubic,format=nv12")
    };
    let kbps = output.kbps;
    a.extend([
        "-vf".into(),
        format!("{select},{scale},{}", setparams(source)),
        // The IVF clock supplies the nominal fps for NVENC rate control.
        // The worker restores the original 90 kHz timestamp after encoding.
        "-fps_mode".into(),
        "passthrough".into(),
        "-enc_time_base:v".into(),
        format!("1:{}", output.fps),
        "-c:v".into(),
        "av1_nvenc".into(),
        "-preset".into(),
        "p4".into(),
        "-tune".into(),
        "ull".into(),
        "-rc".into(),
        "cbr".into(),
        "-b:v".into(),
        format!("{kbps}k"),
        "-maxrate".into(),
        format!("{kbps}k"),
        "-bufsize".into(),
        // A one-frame VBV reduces random-access frame bursts. The encoder
        // can exceed this size, especially on a low-bitrate output.
        format!("{}k", kbps.div_ceil(output.fps)),
        // A source may ignore keyframe requests. Supply independent pictures
        // about every 125 ms so a newly joined viewer can still start promptly.
        "-g".into(),
        output.fps.div_ceil(8).to_string(),
        "-bf".into(),
        "0".into(),
        "-rc-lookahead".into(),
        "0".into(),
        "-delay".into(),
        "0".into(),
        "-zerolatency".into(),
        "1".into(),
        "-forced-idr".into(),
        "1".into(),
        "-force_key_frames".into(),
        "source".into(),
        "-flush_packets".into(),
        "1".into(),
        "-f".into(),
        "ivf".into(),
        "pipe:1".into(),
    ]);
    a
}

// One black 320x180 AV1 keyframe. Generate from FFmpeg's color source with
// -frames:v 1 -c:v libaom-av1 -bsf:v av1_metadata=color_primaries=1:transfer_characteristics=1:matrix_coefficients=1 -f ivf.
const PROBE_IVF: &[u8] = include_bytes!("probe.ivf");

async fn run(backend: &Backend, output: &Output, source: &SequenceHeader) -> Result<()> {
    let mut child = Command::new(&backend.ffmpeg)
        .args(args(backend, output, source))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("starting {}", backend.ffmpeg.display()))?;
    let mut input = child.stdin.take().context("missing FFmpeg input pipe")?;
    let write = input.write_all(PROBE_IVF).await;
    drop(input);
    let result = child.wait_with_output().await?;
    ensure!(
        result.status.success(),
        "FFmpeg could not produce an AV1 rendition: {}",
        String::from_utf8_lossy(&result.stderr)
            .trim()
            .chars()
            .take(512)
            .collect::<String>()
    );
    write?;
    let mut encoded = result.stdout.as_slice();
    let header = crate::av1::IvfHeader::read(&mut encoded)?;
    ensure!(
        (header.width, header.height) == (output.width, output.height),
        "incorrect probe dimensions"
    );
    let frame = crate::av1::IvfFrame::read_next(&mut encoded, crate::frame::MAX_FRAME)?
        .context("no encoded probe frame")?;
    ensure!(
        frame.is_keyframe,
        "probe output did not begin with a keyframe"
    );
    let header = SequenceHeader::find(&frame.payload).context("no output sequence header")??;
    super::check_output(&header, source, *output)
}

/// Run a complete miniature rendition using the same arguments as the worker.
/// Try the GPU path first, then the supported software scaling/decoding fallbacks.
pub async fn probe(ffmpeg: PathBuf) -> Result<Backend> {
    let mut sample = PROBE_IVF;
    crate::av1::IvfHeader::read(&mut sample)?;
    let frame = crate::av1::IvfFrame::read_next(&mut sample, crate::frame::MAX_FRAME)?
        .context("missing probe frame")?;
    let source =
        SequenceHeader::find(&frame.payload).context("missing probe sequence header")??;
    let output = Output {
        track: 1,
        width: 256,
        height: 144,
        fps: 30,
        kbps: 600,
    };
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let mut failures = Vec::new();
    for (gpu_decode, gpu_scale) in [(true, true), (true, false), (false, false)] {
        let backend = Backend {
            ffmpeg: ffmpeg.clone(),
            gpu_decode,
            gpu_scale,
        };
        let attempt = deadline.min(Instant::now() + Duration::from_secs(12));
        let error = match timeout_at(attempt, run(&backend, &output, &source)).await {
            Ok(Ok(())) => {
                if !failures.is_empty() {
                    eprintln!("rendition fallback after {}", failures.join("; "));
                }
                return Ok(backend);
            }
            Ok(Err(error)) => error,
            Err(_) => anyhow::anyhow!("FFmpeg probe timed out"),
        };
        let cannot_spawn = error.downcast_ref::<std::io::Error>().is_some_and(|io| {
            matches!(
                io.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            )
        });
        failures.push(format!(
            "gpu_decode={gpu_decode} gpu_scale={gpu_scale}: {error:#}"
        ));
        if cannot_spawn || Instant::now() >= deadline {
            break;
        }
    }
    anyhow::bail!(
        "no usable AV1 NVENC rendition backend: {}",
        failures.join("; ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_sample_is_a_single_bt709_av1_keyframe() -> Result<()> {
        let mut sample = PROBE_IVF;
        let header = crate::av1::IvfHeader::read(&mut sample)?;
        assert_eq!((header.width, header.height), (320, 180));
        let frame = crate::av1::IvfFrame::read_next(&mut sample, crate::frame::MAX_FRAME)?.unwrap();
        assert!(frame.is_keyframe && frame.has_sequence_header);
        assert!(sample.is_empty());
        let source = SequenceHeader::find(&frame.payload).unwrap()?;
        assert_eq!(
            (
                source.bit_depth,
                source.color_primaries,
                source.transfer_characteristics,
                source.matrix_coefficients
            ),
            (8, 1, 1, 1)
        );
        Ok(())
    }
}
