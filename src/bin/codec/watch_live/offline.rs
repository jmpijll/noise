//! Private IVF archive and post-sample full-picture verification.
use crate::{
    ffmpeg::{self, DecodeReport, DecoderBackend, DecoderChoice},
    ivf::IvfHeader,
    pipeline::{DecoderInput as _, Recording},
};
use anyhow::{Context, Result};
use bytes::Bytes;
use serde::Serialize;
use std::path::PathBuf;
use tempfile::TempDir;

/// IVF timestamps carry the share's 90 kHz RTP clock unchanged.
const RTP_HZ: u32 = 90_000;

pub(super) struct Archive {
    track: u8,
    path: PathBuf,
    expected: Option<(u32, u32)>,
    recording: Option<Recording>,
    submitted: u32,
    errors: Vec<String>,
}

impl Archive {
    /// Called once the declared share format is known.
    pub(super) fn open(&mut self, width: u32, height: u32) {
        self.expected = Some((width, height));
        let header = match (u16::try_from(width), u16::try_from(height)) {
            (Ok(width), Ok(height)) => IvfHeader {
                width,
                height,
                fps_num: RTP_HZ,
                fps_den: 1,
                frame_count: 0,
            },
            _ => {
                self.errors
                    .push(format!("format {width}x{height} exceeds IVF limits"));
                return;
            }
        };
        match Recording::open(&self.path, header) {
            Ok(recording) => self.recording = Some(recording),
            Err(error) => self.errors.push(format!("archive open failed: {error:#}")),
        }
    }

    /// Never blocks: the bounded writer drains on a blocking thread. A
    /// full or failed writer marks the archive incomplete; the timed
    /// sample continues unchanged.
    pub(super) fn submit(&mut self, rtp_time: u32, payload: Bytes) {
        self.submitted += 1;
        if !self.errors.is_empty() {
            return;
        }
        let result = match &mut self.recording {
            Some(recording) => recording.submit(u64::from(rtp_time), payload),
            None => Err(anyhow::anyhow!("archive was not opened")),
        };
        if let Err(error) = result {
            self.errors.push(format!(
                "archive stopped at submitted unit {}: {error:#}",
                self.submitted
            ));
        }
    }

    /// Wait for the writer so the file is complete and closed.
    async fn close(&mut self) {
        if let Some(recording) = self.recording.take()
            && let Err(error) = recording.finish(self.submitted).await
        {
            self.errors.push(format!("archive close failed: {error:#}"));
        }
    }
}

pub(super) struct Session {
    dir: TempDir,
    backends: Vec<DecoderBackend>,
    pub(super) archives: Vec<Archive>,
}

#[derive(Serialize)]
pub(super) struct Failure {
    #[serde(skip_serializing_if = "Option::is_none")]
    track: Option<u8>,
    code: &'static str,
    detail: String,
}

#[derive(Serialize)]
struct TrackCheck {
    track: u8,
    submitted_units: u32,
    expected_width: Option<u32>,
    expected_height: Option<u32>,
    archive_complete: bool,
    decode: Option<DecodeReport>,
    ok: bool,
}

#[derive(Serialize)]
struct CrossTrack {
    checked: bool,
    shared_decoded_frame_hashes: usize,
    distinct: bool,
}

#[derive(Serialize)]
pub(super) struct Verification {
    scope: &'static str,
    hash: &'static str,
    pub(super) ok: bool,
    tracks: Vec<TrackCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cross_track: Option<CrossTrack>,
    scratch_removed: bool,
    failures: Vec<Failure>,
}

impl Verification {
    pub(super) fn failure_codes(&self) -> String {
        self.failures
            .iter()
            .map(|f| match f.track {
                Some(track) => format!("track {track} {}", f.code),
                None => f.code.to_string(),
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

impl Session {
    pub(super) fn prepare(tracks: &[u8]) -> Result<Self> {
        let backends = ffmpeg::available_decoders(DecoderChoice::Auto)
            .context("--verify-offline needs an FFmpeg AV1 decoder")?;
        let dir = tempfile::Builder::new()
            .prefix("noise-watch-verify-")
            .tempdir()
            .context("creating private offline verification scratch")?;
        let archives = tracks
            .iter()
            .map(|&track| Archive {
                track,
                path: dir.path().join(format!("watched_track_{track}.ivf")),
                expected: None,
                recording: None,
                submitted: 0,
                errors: Vec::new(),
            })
            .collect();
        Ok(Self {
            dir,
            backends,
            archives,
        })
    }

    /// Close every writer, decode only when all watchers succeeded, then
    /// remove the scratch directory in all cases.
    pub(super) async fn finish(mut self, watched: bool) -> Option<Verification> {
        for archive in &mut self.archives {
            archive.close().await;
        }
        let mut verification = watched.then(Verification::default_scope);
        if let Some(verification) = verification.as_mut() {
            verification.check(&self.archives, &self.backends).await;
        }
        let removed = self.dir.close();
        if let Some(verification) = verification.as_mut() {
            verification.scratch_removed = removed.is_ok();
            if let Err(error) = removed {
                verification.fail(None, "scratch_cleanup_failed", error.to_string());
            }
            verification.ok = verification.failures.is_empty();
        }
        verification
    }
}

impl Verification {
    fn default_scope() -> Self {
        Self {
            scope: "private offline full-picture AV1 decode of every unit submitted to the live decoder, after all timed samples",
            hash: "ffmpeg framehash murmur3 (128-bit)",
            ok: false,
            tracks: Vec::new(),
            cross_track: None,
            scratch_removed: false,
            failures: Vec::new(),
        }
    }

    fn fail(&mut self, track: Option<u8>, code: &'static str, detail: String) {
        self.failures.push(Failure {
            track,
            code,
            detail,
        });
    }

    async fn check(&mut self, archives: &[Archive], backends: &[DecoderBackend]) {
        // Sequential: one full-picture decode at a time.
        for archive in archives {
            let track = archive.track;
            let failed_before = self.failures.len();
            let (expected_width, expected_height) = archive.expected.unzip();
            let archive_complete = archive.errors.is_empty() && archive.expected.is_some();
            let mut decode = None;
            if !archive_complete {
                let detail = if archive.errors.is_empty() {
                    "share format never arrived".into()
                } else {
                    archive.errors.join("; ")
                };
                self.fail(Some(track), "archive_incomplete", detail);
            } else if archive.submitted == 0 {
                self.fail(
                    Some(track),
                    "no_units_submitted",
                    "the live decoder accepted no units".into(),
                );
            } else {
                match ffmpeg::verify_received_ivf(track, archive.path.clone(), backends).await {
                    Ok(report) => decode = Some(report),
                    Err(error) => self.fail(Some(track), "decode_failed", format!("{error:#}")),
                }
            }
            if let Some(report) = &decode {
                self.judge(archive, report);
            }
            self.tracks.push(TrackCheck {
                track,
                submitted_units: archive.submitted,
                expected_width,
                expected_height,
                archive_complete,
                decode,
                ok: self.failures.len() == failed_before,
            });
        }
        if let [one, two] = self.tracks.as_slice() {
            let pair = one.decode.as_ref().zip(two.decode.as_ref());
            let checked = pair.is_some_and(|(a, b)| a.decode_ok && b.decode_ok);
            let shared = pair.map_or(0, |(a, b)| {
                a.frame_hashes.intersection(&b.frame_hashes).count()
            });
            let distinct = checked
                && shared == 0
                && pair.is_some_and(|(a, b)| {
                    a.distinct_decoded_frames > 0 && b.distinct_decoded_frames > 0
                });
            let detail = format!(
                "tracks {} and {}: checked={checked} shared_decoded_frame_hashes={shared}",
                one.track, two.track
            );
            self.cross_track = Some(CrossTrack {
                checked,
                shared_decoded_frame_hashes: shared,
                distinct,
            });
            if !checked {
                self.fail(None, "cross_track_unverified", detail);
            } else if !distinct {
                self.fail(None, "cross_track_hash_collision", detail);
            }
        }
    }

    fn judge(&mut self, archive: &Archive, report: &DecodeReport) {
        let track = Some(archive.track);
        if !report.decode_ok {
            let error = report.error.as_deref().unwrap_or("unknown decode error");
            self.fail(track, "decode_failed", error.to_string());
            return;
        }
        if report.probed_codec != "av1" {
            let detail = format!("ffprobe reported {}", report.probed_codec);
            self.fail(track, "codec_mismatch", detail);
        }
        if let Some((width, height)) = archive.expected
            && (report.decoded_width, report.decoded_height) != (width, height)
        {
            let detail = format!(
                "decoded {}x{} != declared {width}x{height}",
                report.decoded_width, report.decoded_height
            );
            self.fail(track, "dimension_mismatch", detail);
        }
        if report.decoded_frames != archive.submitted {
            let detail = format!(
                "decoded_frames={} != submitted_units={}",
                report.decoded_frames, archive.submitted
            );
            self.fail(track, "decoded_count_mismatch", detail);
        }
    }
}
