//! Observe decoded pixels while the source clock and the relay are running.
//! The pixel ID is independent of IVF timestamps and transport bookkeeping.

use std::{
    process::Stdio,
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
};

use anyhow::{Context, Result, anyhow, ensure};
use bytes::Bytes;
use noise_relay::av1::{IvfHeader, ivf_frame_header_bytes};
use serde::Serialize;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::{Duration, Instant, timeout},
};

use crate::{
    clocked::{self, SourceTimes},
    ffmpeg::DecoderBackend,
    ivf::percentile_u64,
    pipeline::{ON_TIME_BUDGET, PipelineConfig},
};

#[derive(Debug, Serialize)]
pub struct Report {
    pub error: Option<String>,
    pub track: u8,
    pub decoder: &'static str,
    /// Negative means the device and surfaces were ready before frame zero.
    pub native_ready_offset_us: Option<i64>,
    pub scheduled: u32,
    pub submitted_total: usize,
    pub input_overflow: u32,
    /// Packets offered after the worker had already exited (not overflow).
    pub input_after_exit: u32,
    pub observed_total: usize,
    pub observed_measured: u32,
    pub invalid_markers: u32,
    /// Native only: valid pixel IDs whose NVDEC timestamp names another
    /// input. The pixel ID stays authoritative for matching and latency.
    pub timestamp_mismatches: Option<u32>,
    pub pixel_ids_match_input: bool,
    pub scheduled_on_time_75ms: u32,
    pub source_on_time_75ms: u32,
    pub scheduled_to_pixel_p95_us: Option<u64>,
    /// Nearest rank over all scheduled ticks, including ticks with no observed picture.
    pub all_scheduled_to_pixel_p95_us: Option<u64>,
    pub source_to_pixel_p95_us: Option<u64>,
    pub decoder_input_to_pixel_p95_us: Option<u64>,
    pub first_pixel_us: Option<u64>,
    pub first_pixel_sequence: Option<u32>,
    pub first_pixel_decoder_input_to_pixel_us: Option<u64>,
    pub setup_to_first_pixel_us: Option<u64>,
    pub max_progress_gap_us: u64,
    pub max_progress_gap_start_us: u64,
}

/// Time allowed for the worker to drain after input closes.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
/// Further time allowed after cancellation before the worker is detached.
const CANCEL_GRACE: Duration = Duration::from_secs(2);

pub struct Decoder {
    input: Option<mpsc::Sender<(u64, Bytes)>>,
    cancel: Option<oneshot::Sender<()>>,
    submitted: Vec<(u32, Instant)>,
    overflow: u32,
    after_exit: u32,
    /// Written by the worker as pictures appear, so frames observed before a
    /// failure or a timeout are still reported.
    observations: Arc<Mutex<Observations>>,
    /// First fatal worker error, published as soon as it happens.
    failure: Arc<OnceLock<String>>,
    worker: JoinHandle<Result<()>>,
    backend: &'static str,
    track: u8,
}

#[derive(Default)]
struct Observations {
    frames: Vec<(u32, Instant)>,
    invalid: u32,
    timestamp_mismatches: u32,
    ready: Option<Instant>,
}

impl Observations {
    /// Account for one decoded picture. `timestamp` is the container
    /// timestamp the decoder attached, when it reports one.
    fn record(
        &mut self,
        track: u8,
        total: u32,
        marker: Option<(u8, u32)>,
        timestamp: Option<i64>,
        at: Instant,
    ) -> Result<()> {
        ensure!(
            self.frames.len() + (self.invalid as usize) < total as usize,
            "decoder produced extra frames"
        );
        match marker {
            Some((id, seq)) if id == track && seq < total => {
                if timestamp.is_some_and(|t| t != i64::from(seq)) {
                    self.timestamp_mismatches += 1;
                }
                self.frames.push((seq, at));
            }
            _ => self.invalid += 1,
        }
        Ok(())
    }
}

fn lock(observations: &Mutex<Observations>) -> MutexGuard<'_, Observations> {
    observations.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Decoder {
    pub async fn check_backend(
        backend: DecoderBackend,
        header: IvfHeader,
        payload: Bytes,
    ) -> Result<()> {
        let mut decoder = Self::new(1, backend, header, 1)?;
        decoder.submit(0, payload);
        drop(decoder.input.take());
        (&mut decoder.worker).await??;
        let observed = std::mem::take(&mut *lock(&decoder.observations));
        ensure!(
            observed.invalid == 0 && matches!(observed.frames.as_slice(), [(0, _)]),
            "test frame ID was lost during live decode"
        );
        Ok(())
    }

    pub fn new(track: u8, backend: DecoderBackend, header: IvfHeader, total: u32) -> Result<Self> {
        let mut cmd = Command::new("ffmpeg");
        cmd.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-xerror",
            "-probesize",
            "32",
            "-analyzeduration",
            "0",
            "-fpsprobesize",
            "0",
            "-flags",
            "low_delay",
        ]);
        match backend {
            DecoderBackend::Av1Cuvid => {
                cmd.args([
                    "-init_hw_device",
                    "cuda=noise:0,primary_ctx=1",
                    "-hwaccel",
                    "cuda",
                    "-hwaccel_device",
                    "noise",
                    "-hwaccel_output_format",
                    "cuda",
                    "-c:v",
                    "av1_cuvid",
                    "-resize",
                    "640x360",
                ]);
            }
            DecoderBackend::D3d11va => {
                cmd.args(["-hwaccel", "d3d11va", "-c:v", "av1"]);
            }
            DecoderBackend::LibDav1d => {
                cmd.args(["-c:v", "libdav1d", "-max_frame_delay", "1"]);
            }
            DecoderBackend::NativeAv1 => {
                cmd.args(["-c:v", "av1"]);
            }
        }
        let filter = if backend == DecoderBackend::Av1Cuvid {
            "hwdownload,format=nv12,scale=640:360:flags=neighbor,format=gray,crop=512:16:0:0"
        } else {
            "scale=640:360:flags=neighbor,format=gray,crop=512:16:0:0"
        };
        let mut child = cmd
            .args([
                "-f",
                "ivf",
                "-i",
                "pipe:0",
                "-an",
                "-vf",
                filter,
                "-fps_mode",
                "passthrough",
                "-c:v",
                "rawvideo",
                "-threads:v",
                "1",
                "-pix_fmt",
                "gray",
                "-flush_packets",
                "1",
                "-f",
                "rawvideo",
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = child.stdin.take().context("live decoder stdin")?;
        let mut stdout = child.stdout.take().context("live decoder stdout")?;
        let stderr = child.stderr.take().context("live decoder stderr")?;
        let (input, mut queue) = mpsc::channel::<(u64, Bytes)>(32);
        // Dropping the handle also closes this channel. The worker then kills
        // and waits on FFmpeg, even if the parent benchmark was cancelled.
        let (cancel, stopped) = oneshot::channel::<()>();
        let observations = Arc::new(Mutex::new(Observations::default()));
        let failure = Arc::new(OnceLock::new());
        let (shared, failed) = (observations.clone(), failure.clone());
        let worker = tokio::spawn(async move {
            let send = async {
                let mut header = header;
                header.frame_count = 0;
                stdin.write_all(&header.to_bytes()).await?;
                while let Some((pts, frame)) = queue.recv().await {
                    stdin
                        .write_all(&ivf_frame_header_bytes(frame.len() as u32, pts))
                        .await?;
                    stdin.write_all(&frame).await?;
                }
                drop(stdin);
                anyhow::Ok(())
            };
            let observe = async {
                let mut patch = vec![0; 32 * clocked::CELL * clocked::CELL];
                lock(&shared).frames.reserve(total as usize);
                loop {
                    let n = stdout.read(&mut patch).await?;
                    if n == 0 {
                        break;
                    }
                    stdout.read_exact(&mut patch[n..]).await?;
                    let now = Instant::now();
                    lock(&shared).record(
                        track,
                        total,
                        clocked::decode_marker(&patch),
                        None,
                        now,
                    )?;
                }
                anyhow::Ok(())
            };
            let logs = tokio::spawn(async move {
                let mut bytes = Vec::new();
                let _ = stderr.take(16_384).read_to_end(&mut bytes).await;
                String::from_utf8_lossy(&bytes).into_owned()
            });
            let run = async {
                tokio::try_join!(send, observe)?;
                let status = child.wait().await?;
                ensure!(status.success(), "FFmpeg exited with {status}");
                anyhow::Ok(())
            };
            let result = tokio::select! {
                result = run => result,
                _ = stopped => Err(anyhow::anyhow!("live decoder cancelled")),
            };
            if result.is_err() && child.id().is_some() {
                let _ = child.kill().await;
            }
            let log = logs.await.unwrap_or_default();
            let result = result.with_context(|| format!("live decoder track {track}: {log}"));
            if let Err(error) = &result {
                let _ = failed.set(format!("{error:#}"));
            }
            result
        });
        Ok(Self {
            input: Some(input),
            cancel: Some(cancel),
            submitted: Vec::with_capacity(total as usize),
            overflow: 0,
            after_exit: 0,
            observations,
            failure,
            worker,
            backend: backend.name(),
            track,
        })
    }

    #[cfg(all(windows, feature = "native-nvidia"))]
    pub fn native(track: u8, header: IvfHeader, total: u32) -> Result<Self> {
        use noise_relay::native_video::decoder::{Decoder as Nvdec, LumaReadback, Picture};
        let (input, mut queue) = mpsc::channel::<(u64, Bytes)>(32);
        let (cancel, mut stopped) = oneshot::channel::<()>();
        let observations = Arc::new(Mutex::new(Observations::default()));
        let failure = Arc::new(OnceLock::new());
        let (shared, failed) = (observations.clone(), failure.clone());
        let worker = tokio::task::spawn_blocking(move || {
            let observe = |pictures: Vec<Picture>| -> Result<()> {
                for picture in pictures {
                    let now = Instant::now();
                    let marker = clocked::decode_marker(&picture.luma);
                    lock(&shared).record(track, total, marker, Some(picture.timestamp), now)?;
                }
                Ok(())
            };
            // Pictures read back before a decode error are still counted.
            let settle = |device: &mut Nvdec, decoded: Result<Vec<Picture>>| match decoded {
                Ok(pictures) => observe(pictures),
                Err(error) => {
                    let _ = observe(device.take_pictures());
                    Err(error)
                }
            };
            let mut run = || -> Result<()> {
                let mut device = Nvdec::new(
                    (header.width.into(), header.height.into()),
                    LumaReadback {
                        output: (640, 360),
                        region: (32 * clocked::CELL as u32, clocked::CELL as u32),
                    },
                )
                .context("native NVDEC startup")?;
                {
                    let mut observations = lock(&shared);
                    observations.ready = Some(Instant::now());
                    observations.frames.reserve(total as usize);
                }
                while let Some((pts, bytes)) = queue.blocking_recv() {
                    ensure!(
                        matches!(stopped.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
                        "decoder cancelled"
                    );
                    let decoded = device.decode(&bytes, i64::try_from(pts)?);
                    settle(&mut device, decoded)?;
                }
                let decoded = device.finish();
                settle(&mut device, decoded)
            };
            let result = run().with_context(|| format!("native live decoder track {track}"));
            if let Err(error) = &result {
                // Publish before the queue closes, so a caller that sees
                // rejected input can already read the cause.
                let message = format!("{error:#}");
                eprintln!("{message}");
                let _ = failed.set(message);
            }
            drop(queue);
            result
        });
        Ok(Self {
            input: Some(input),
            cancel: Some(cancel),
            submitted: Vec::with_capacity(total as usize),
            overflow: 0,
            after_exit: 0,
            observations,
            failure,
            worker,
            backend: "native_nvdec",
            track,
        })
    }

    #[cfg(not(all(windows, feature = "native-nvidia")))]
    pub fn native(_: u8, _: IvfHeader, _: u32) -> Result<Self> {
        anyhow::bail!("build on Windows with --features native-nvidia")
    }

    pub fn submit(&mut self, seq: u64, payload: Bytes) {
        let now = Instant::now();
        match self.input.as_ref().map(|q| q.try_send((seq, payload))) {
            Some(Ok(())) => self.submitted.push((seq as u32, now)),
            Some(Err(mpsc::error::TrySendError::Closed(_))) => self.after_exit += 1,
            _ => self.overflow += 1,
        }
    }

    /// The worker's fatal error, available as soon as it failed. Does not
    /// wait; `finish` still reports the same error and all prior frames.
    pub fn failure(&self) -> Option<&str> {
        self.failure.get().map(String::as_str)
    }

    pub async fn finish(
        mut self,
        cfg: PipelineConfig,
        start: Instant,
        setup_started: Instant,
        times: SourceTimes,
    ) -> Result<Report> {
        drop(self.input.take());
        let outcome = match timeout(DRAIN_TIMEOUT, &mut self.worker).await {
            Ok(result) => result
                .map_err(anyhow::Error::from)
                .and_then(|output| output),
            Err(_) => {
                drop(self.cancel.take());
                // A blocking driver call cannot be interrupted, so never wait
                // on it without a bound. An async worker is aborted, which
                // kills FFmpeg through kill_on_drop.
                let stuck = timeout(CANCEL_GRACE, &mut self.worker).await.is_err();
                self.worker.abort();
                let cause = self
                    .failure()
                    .map(|f| format!(" after: {f}"))
                    .unwrap_or_default();
                Err(if stuck {
                    anyhow!(
                        "live decoder did not drain within {DRAIN_TIMEOUT:?} and was still running {CANCEL_GRACE:?} after cancellation{cause}"
                    )
                } else {
                    anyhow!("live decoder did not drain within {DRAIN_TIMEOUT:?}{cause}")
                })
            }
        };
        // Whatever was observed before a failure or timeout stays reported;
        // the error keeps pixel_ids_match_input false.
        let output = std::mem::take(&mut *lock(&self.observations));
        let mut error = outcome.err().map(|e| format!("{e:#}"));
        let mut ids_match = self
            .submitted
            .iter()
            .map(|x| x.0)
            .eq(output.frames.iter().map(|x| x.0))
            && output.invalid == 0
            && self.overflow == 0
            && self.after_exit == 0
            && error.is_none();
        let mut source_us = Vec::new();
        let mut scheduled_us = Vec::new();
        let mut decoder_us = Vec::new();
        let mut source_on_time = 0;
        let mut scheduled_on_time = 0;
        let sample_end = cfg.due(start, cfg.total_frames());
        let mut previous = cfg.due(start, cfg.warmup_frames());
        let mut max_gap = Duration::ZERO;
        let mut max_gap_start = previous;
        let first_pixel_us = output
            .frames
            .first()
            .map(|(_, at)| at.duration_since(start).as_micros() as u64);
        let mut last_id = None;
        for &(seq, at) in &output.frames {
            if last_id.is_some_and(|last| seq <= last) {
                ids_match = false;
                error
                    .get_or_insert_with(|| format!("decoded ID {seq} repeated or moved backwards"));
                continue;
            }
            last_id = Some(seq);
            let Ok(created) = times.at(seq) else {
                ids_match = false;
                error.get_or_insert_with(|| format!("decoded ID {seq} has no source timestamp"));
                continue;
            };
            let Some(source) = at.checked_duration_since(created) else {
                ids_match = false;
                error.get_or_insert_with(|| format!("decoded ID {seq} appeared before its source"));
                continue;
            };
            if seq < cfg.warmup_frames() {
                continue;
            }
            let scheduled = at.duration_since(cfg.due(start, seq));
            source_on_time += u32::from(source <= ON_TIME_BUDGET);
            scheduled_on_time += u32::from(scheduled <= ON_TIME_BUDGET);
            source_us.push(source.as_micros() as u64);
            scheduled_us.push(scheduled.as_micros() as u64);
            if let Ok(index) = self.submitted.binary_search_by_key(&seq, |s| s.0) {
                decoder_us.push(at.duration_since(self.submitted[index].1).as_micros() as u64);
            }
            let progress = at.min(sample_end);
            let gap = progress.saturating_duration_since(previous);
            if gap > max_gap {
                max_gap = gap;
                max_gap_start = previous;
            }
            previous = previous.max(progress);
        }
        let trailing = sample_end.saturating_duration_since(previous);
        if trailing > max_gap {
            max_gap = trailing;
            max_gap_start = previous;
        }
        source_us.sort_unstable();
        scheduled_us.sort_unstable();
        decoder_us.sort_unstable();
        Ok(Report {
            error,
            track: self.track,
            decoder: self.backend,
            native_ready_offset_us: output.ready.map(|ready| {
                if ready >= start {
                    ready.duration_since(start).as_micros() as i64
                } else {
                    -(start.duration_since(ready).as_micros() as i64)
                }
            }),
            scheduled: cfg.measured_frames(),
            submitted_total: self.submitted.len(),
            input_overflow: self.overflow,
            input_after_exit: self.after_exit,
            observed_total: output.frames.len() + output.invalid as usize,
            observed_measured: source_us.len() as u32,
            invalid_markers: output.invalid,
            timestamp_mismatches: (self.backend == "native_nvdec")
                .then_some(output.timestamp_mismatches),
            pixel_ids_match_input: ids_match,
            scheduled_on_time_75ms: scheduled_on_time,
            source_on_time_75ms: source_on_time,
            scheduled_to_pixel_p95_us: percentile_u64(&scheduled_us, 95),
            all_scheduled_to_pixel_p95_us: crate::ivf::scheduled_p95(
                &scheduled_us,
                cfg.measured_frames(),
            ),
            source_to_pixel_p95_us: percentile_u64(&source_us, 95),
            decoder_input_to_pixel_p95_us: percentile_u64(&decoder_us, 95),
            first_pixel_us,
            first_pixel_sequence: output.frames.first().map(|f| f.0),
            first_pixel_decoder_input_to_pixel_us: output.frames.first().and_then(|(id, at)| {
                let index = self
                    .submitted
                    .binary_search_by_key(id, |frame| frame.0)
                    .ok()?;
                Some(
                    at.saturating_duration_since(self.submitted[index].1)
                        .as_micros() as u64,
                )
            }),
            setup_to_first_pixel_us: output
                .frames
                .first()
                .map(|f| f.1.duration_since(setup_started).as_micros() as u64),
            max_progress_gap_us: max_gap.as_micros() as u64,
            max_progress_gap_start_us: max_gap_start.saturating_duration_since(start).as_micros()
                as u64,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_mismatch_is_counted_apart_from_pixel_ids() {
        let mut seen = Observations::default();
        let at = Instant::now();
        seen.record(1, 4, Some((1, 0)), Some(0), at).unwrap();
        seen.record(1, 4, Some((1, 1)), Some(7), at).unwrap();
        seen.record(1, 4, Some((1, 2)), None, at).unwrap();
        assert_eq!(
            seen.frames.iter().map(|f| f.0).collect::<Vec<_>>(),
            [0, 1, 2]
        );
        assert_eq!((seen.invalid, seen.timestamp_mismatches), (0, 1));
    }

    #[test]
    fn foreign_unreadable_and_out_of_range_markers_are_invalid() {
        let mut seen = Observations::default();
        let at = Instant::now();
        seen.record(1, 4, Some((2, 0)), Some(0), at).unwrap();
        seen.record(1, 4, None, Some(1), at).unwrap();
        seen.record(1, 4, Some((1, 4)), Some(4), at).unwrap();
        assert!(seen.frames.is_empty());
        assert_eq!((seen.invalid, seen.timestamp_mismatches), (3, 0));
    }

    #[test]
    fn extra_pictures_fail_without_discarding_earlier_ones() {
        let mut seen = Observations::default();
        let at = Instant::now();
        seen.record(1, 2, Some((1, 0)), None, at).unwrap();
        seen.record(1, 2, None, None, at).unwrap();
        assert!(seen.record(1, 2, Some((1, 1)), None, at).is_err());
        assert_eq!((seen.frames.len(), seen.invalid), (1, 1));
    }
}
