//! Stereo 48 kHz Float32 LE PCM -> 10 ms Opus game-audio publisher worker.

use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use noise_relay::client::{
    Login,
    audio::{FRAMES, Publisher, RATE, Source},
    playback::Publication,
    publish::TrackBusy,
};
use tokio::sync::oneshot;

use crate::SourceFence;

pub const SAMPLE_RATE: u32 = RATE;
pub const FRAMES_PER_PACKET: usize = FRAMES;
pub const CHANNELS: usize = 2;
pub const SAMPLES_PER_PACKET: usize = FRAMES_PER_PACKET * CHANNELS;
pub const AUDIO_BIND_TIMEOUT: Duration = Duration::from_secs(5);
pub const AUDIO_STOP_TIMEOUT: Duration = Duration::from_secs(2);

const AUDIO_QUEUE_CAPACITY: usize = 16;
const TRACK_BUSY_RETRIES: [Duration; 5] = [
    Duration::from_millis(50),
    Duration::from_millis(100),
    Duration::from_millis(150),
    Duration::from_millis(250),
    Duration::from_millis(350),
];

/// Convert one normalized IEEE-754 float sample into signed PCM16.
#[inline]
pub fn f32_to_i16(sample: f32) -> i16 {
    if !sample.is_finite() {
        return 0;
    }
    (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

/// Reframe arbitrary interleaved stereo Float32 LE PCM chunks into exact 10 ms
/// (`480` stereo frames = `960` `i16` samples) Opus input frames.
pub struct PcmFramer {
    buf: Vec<i16>,
}

impl Default for PcmFramer {
    fn default() -> Self {
        Self {
            buf: Vec::with_capacity(SAMPLES_PER_PACKET),
        }
    }
}

impl PcmFramer {
    pub fn clear(&mut self) {
        self.buf.clear();
    }

    pub fn push_f32_le(
        &mut self,
        bytes: &[u8],
        should_abort: &impl Fn() -> bool,
        mut on_frame: impl FnMut(&[i16; SAMPLES_PER_PACKET]) -> Result<()>,
    ) -> Result<()> {
        ensure!(
            bytes.len().is_multiple_of(8),
            "stereo f32 PCM length must be a multiple of 8 bytes"
        );
        for pair in bytes.chunks_exact(8) {
            if should_abort() {
                self.buf.clear();
                return Ok(());
            }
            let left = f32::from_le_bytes([pair[0], pair[1], pair[2], pair[3]]);
            let right = f32::from_le_bytes([pair[4], pair[5], pair[6], pair[7]]);
            self.buf.push(f32_to_i16(left));
            self.buf.push(f32_to_i16(right));
            if self.buf.len() == SAMPLES_PER_PACKET {
                let frame: &[i16; SAMPLES_PER_PACKET] =
                    self.buf.as_slice().try_into().expect("exact 10ms frame");
                let result = on_frame(frame);
                self.buf.clear();
                result?;
            }
        }
        Ok(())
    }
}

/// Monotonic 48 kHz sample clock that advances across pause/resume or audio
/// disable/enable gaps using wall-clock time so receivers do not discard
/// resumed packets or play them early.
#[derive(Debug, Default)]
pub struct AudioClock {
    next_sample: u64,
    last_sent: Option<Instant>,
    rebase_needed: bool,
}

impl AudioClock {
    pub fn rebase(&mut self) {
        self.rebase_needed = true;
    }

    pub fn next_timestamp(&mut self, now: Instant) -> u64 {
        if std::mem::take(&mut self.rebase_needed)
            && let Some(last) = self.last_sent
        {
            let elapsed_us = now.saturating_duration_since(last).as_micros() as u64;
            let advance = elapsed_us.saturating_mul(u64::from(SAMPLE_RATE)) / 1_000_000;
            self.next_sample = self.next_sample.wrapping_add(advance);
        }
        let stamp = self.next_sample;
        self.next_sample = self.next_sample.wrapping_add(FRAMES_PER_PACKET as u64);
        self.last_sent = Some(now);
        stamp
    }
}

#[derive(Default)]
pub struct AudioCounters {
    pub packets_sent: AtomicU64,
    pub dropped: AtomicU64,
}

impl AudioCounters {
    pub fn sent(&self) -> u64 {
        self.packets_sent.load(Ordering::Relaxed)
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioState {
    Off,
    Binding,
    Bound,
    Failed(String),
}

impl AudioState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Binding => "binding",
            Self::Bound => "bound",
            Self::Failed(_) => "failed",
        }
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            Self::Failed(msg) => Some(msg.as_str()),
            _ => None,
        }
    }
}

enum AudioCmd {
    Pcm(u64, Vec<u8>, SourceFence),
    Hold,
    Resume,
}

pub enum AudioEvent {
    Bound,
    BindFailed { ended: bool, message: String },
    Ended { message: Option<String> },
}

type AudioRun = Pin<Box<dyn Future<Output = Result<()>> + Send>>;

pub struct AudioTask {
    tx: Option<mpsc::SyncSender<AudioCmd>>,
    held: Arc<AtomicBool>,
    rebase: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    stop_tx: Option<oneshot::Sender<()>>,
    bound: Option<oneshot::Receiver<()>>,
    bind_deadline: tokio::time::Instant,
    run: AudioRun,
    counters: Arc<AudioCounters>,
}

impl AudioTask {
    pub fn start(
        login: Login,
        channel: i64,
        audio_track: u8,
        video_track: u8,
        publication: Option<Publication>,
        initially_paused: bool,
        counters: Arc<AudioCounters>,
    ) -> Self {
        let (tx, rx) = mpsc::sync_channel::<AudioCmd>(AUDIO_QUEUE_CAPACITY);
        let (bound_tx, bound_rx) = oneshot::channel::<()>();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let held = Arc::new(AtomicBool::new(initially_paused));
        let rebase = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::new(AtomicBool::new(false));

        let run = Box::pin(run_audio_task(
            login,
            channel,
            audio_track,
            video_track,
            publication,
            rx,
            bound_tx,
            stop_rx,
            held.clone(),
            rebase.clone(),
            stop_flag.clone(),
            counters.clone(),
        ));

        Self {
            tx: Some(tx),
            held,
            rebase,
            stop_flag,
            stop_tx: Some(stop_tx),
            bound: Some(bound_rx),
            bind_deadline: tokio::time::Instant::now() + AUDIO_BIND_TIMEOUT,
            run,
            counters,
        }
    }

    pub fn is_bound(&self) -> bool {
        self.bound.is_none()
    }

    pub fn push_pcm(&self, source: u64, pcm: Vec<u8>, fence: SourceFence) {
        if self.bound.is_some() || self.held.load(Ordering::Acquire) {
            return;
        }
        if let Some(tx) = &self.tx {
            match tx.try_send(AudioCmd::Pcm(source, pcm, fence)) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(_)) => {
                    self.counters.dropped.fetch_add(1, Ordering::Relaxed);
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {}
            }
        }
    }

    pub fn set_paused(&self, paused: bool) {
        self.held.store(paused, Ordering::Release);
        self.rebase.store(true, Ordering::Release);
        if let Some(tx) = &self.tx {
            let cmd = if paused {
                AudioCmd::Hold
            } else {
                AudioCmd::Resume
            };
            let _ = tx.try_send(cmd);
        }
    }

    pub async fn next_event(&mut self) -> AudioEvent {
        match self.bound.as_mut() {
            Some(binding) => tokio::select! {
                res = tokio::time::timeout_at(self.bind_deadline, binding) => match res {
                    Ok(Ok(())) => {
                        self.bound = None;
                        AudioEvent::Bound
                    }
                    Ok(Err(_)) => AudioEvent::BindFailed {
                        ended: false,
                        message: "audio bind aborted".to_owned(),
                    },
                    Err(_) => AudioEvent::BindFailed {
                        ended: false,
                        message: "audio bind timed out".to_owned(),
                    },
                },
                res = self.run.as_mut() => {
                    let message = match res {
                        Ok(()) => "audio track closed during bind".to_owned(),
                        Err(err) => err.to_string(),
                    };
                    AudioEvent::BindFailed { ended: true, message }
                }
            },
            None => {
                let res = self.run.as_mut().await;
                let message = res.err().map(|e| e.to_string());
                AudioEvent::Ended { message }
            }
        }
    }

    pub async fn stop(mut self) {
        self.stop_flag.store(true, Ordering::Release);
        self.held.store(true, Ordering::Release);
        if let Some(stop_tx) = self.stop_tx.take() {
            let _ = stop_tx.send(());
        }
        drop(self.tx.take());
        let _ = tokio::time::timeout(AUDIO_STOP_TIMEOUT, self.run).await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_audio_task(
    login: Login,
    channel: i64,
    audio_track: u8,
    video_track: u8,
    publication: Option<Publication>,
    rx: mpsc::Receiver<AudioCmd>,
    bound_tx: oneshot::Sender<()>,
    mut stop_rx: oneshot::Receiver<()>,
    held: Arc<AtomicBool>,
    rebase: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    counters: Arc<AudioCounters>,
) -> Result<()> {
    let publisher = open_with_retry(&mut stop_rx, || async {
        match publication {
            Some(video) => Publisher::open_game(&login, channel, audio_track, video).await,
            None => {
                Publisher::open(&login, channel, audio_track, Source::Game { video_track }).await
            }
        }
    })
    .await?;

    let Some(mut publisher) = publisher else {
        return Ok(());
    };

    if stop_flag.load(Ordering::Acquire) {
        return Ok(());
    }

    let _ = bound_tx.send(());

    let worker_stop = stop_flag.clone();
    let mut worker = tokio::task::spawn_blocking(move || -> Result<()> {
        let mut framer = PcmFramer::default();
        let mut clock = AudioClock::default();
        let mut previous = None;
        while !worker_stop.load(Ordering::Acquire) && publisher.game_active()? {
            if rebase.swap(false, Ordering::AcqRel) {
                framer.clear();
                clock.rebase();
            }
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(AudioCmd::Pcm(source, bytes, fence)) => {
                    let should_abort =
                        || held.load(Ordering::Acquire) || worker_stop.load(Ordering::Acquire);
                    if should_abort() || !fence.allows(source) {
                        continue;
                    }
                    // A saturated command queue can miss Hold or Resume.
                    if previous.replace(source) != Some(source) {
                        framer.clear();
                        clock.rebase();
                    }
                    let send_result = framer.push_f32_le(&bytes, &should_abort, |frame| {
                        if !fence.allows(source) {
                            return Ok(());
                        }
                        let ts = clock.next_timestamp(Instant::now());
                        if publisher
                            .send_if(ts, frame, || !should_abort() && fence.allows(source))?
                        {
                            counters.packets_sent.fetch_add(1, Ordering::Relaxed);
                        }
                        Ok(())
                    });
                    if let Err(err) = send_result {
                        if !publisher.game_active()? {
                            break;
                        }
                        return Err(err);
                    }
                }
                Ok(AudioCmd::Hold) => {
                    framer.clear();
                    clock.rebase();
                }
                Ok(AudioCmd::Resume) => {
                    framer.clear();
                    clock.rebase();
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        Ok(())
    });

    tokio::select! {
        joined = &mut worker => joined?,
        _ = &mut stop_rx => {
            stop_flag.store(true, Ordering::Release);
            let _ = worker.await;
            Ok(())
        }
    }
}

async fn open_with_retry<T, F, Fut>(
    stop_rx: &mut oneshot::Receiver<()>,
    mut open: F,
) -> Result<Option<T>>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let mut attempt = 0;
    loop {
        let joined = tokio::select! {
            _ = &mut *stop_rx => return Ok(None),
            joined = open() => joined,
        };
        match joined {
            Ok(publisher) => return Ok(Some(publisher)),
            Err(err) if err.is::<TrackBusy>() && attempt < TRACK_BUSY_RETRIES.len() => {
                let delay = TRACK_BUSY_RETRIES[attempt];
                attempt += 1;
                tokio::select! {
                    _ = &mut *stop_rx => return Ok(None),
                    () = tokio::time::sleep(delay) => {}
                }
            }
            Err(err) => return Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f32_stereo_bytes(pairs: &[(f32, f32)]) -> Vec<u8> {
        let mut out = Vec::with_capacity(pairs.len() * 8);
        for &(l, r) in pairs {
            out.extend_from_slice(&l.to_le_bytes());
            out.extend_from_slice(&r.to_le_bytes());
        }
        out
    }

    #[test]
    fn f32_to_i16_clamps_and_sanitizes_non_finite() {
        assert_eq!(f32_to_i16(0.0), 0);
        assert_eq!(f32_to_i16(1.0), 32767);
        assert_eq!(f32_to_i16(-1.0), -32767);
        assert_eq!(f32_to_i16(2.5), 32767);
        assert_eq!(f32_to_i16(-2.5), -32767);
        assert_eq!(f32_to_i16(f32::NAN), 0);
        assert_eq!(f32_to_i16(f32::INFINITY), 0);
        assert_eq!(f32_to_i16(f32::NEG_INFINITY), 0);
    }

    #[test]
    fn pcm_framer_reframes_arbitrary_chunk_sizes_and_clears_on_pause() {
        let mut framer = PcmFramer::default();
        let mut frames = Vec::new();

        // Feed 300 stereo frames (< 480): no packet yet.
        let chunk1 = f32_stereo_bytes(&vec![(0.5, -0.5); 300]);
        framer
            .push_f32_le(&chunk1, &|| false, |f| {
                frames.push(*f);
                Ok(())
            })
            .unwrap();
        assert!(frames.is_empty());

        // Feed 700 stereo frames -> 300 + 700 = 1000 = 2 full 480-frame packets + 40 leftover.
        let chunk2 = f32_stereo_bytes(&vec![(0.25, -0.25); 700]);
        framer
            .push_f32_le(&chunk2, &|| false, |f| {
                frames.push(*f);
                Ok(())
            })
            .unwrap();
        assert_eq!(frames.len(), 2);
        // First 300 pairs of frame 0 came from chunk1 (~16384, -16384).
        assert_eq!(frames[0][0], f32_to_i16(0.5));
        assert_eq!(frames[0][1], f32_to_i16(-0.5));
        assert_eq!(frames[0][600], f32_to_i16(0.25));
        assert_eq!(frames[0][601], f32_to_i16(-0.25));

        // Clear on pause drops the 40 leftover stereo frames so resumed audio starts clean.
        framer.clear();
        let chunk3 = f32_stereo_bytes(&vec![(1.0, -1.0); 480]);
        framer
            .push_f32_le(&chunk3, &|| false, |f| {
                frames.push(*f);
                Ok(())
            })
            .unwrap();
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[2][0], 32767);
        assert_eq!(frames[2][1], -32767);
    }

    #[test]
    fn audio_clock_advances_monotonically_and_rebases_across_pause() {
        let mut clock = AudioClock::default();
        let t0 = Instant::now();
        assert_eq!(clock.next_timestamp(t0), 0);
        assert_eq!(clock.next_timestamp(t0 + Duration::from_millis(10)), 480);

        // Pause for 500 ms (24,000 samples at 48 kHz) then resume.
        clock.rebase();
        let resumed = clock.next_timestamp(t0 + Duration::from_millis(510));
        assert_eq!(resumed, 960 + 24_000);
        assert_eq!(
            clock.next_timestamp(t0 + Duration::from_millis(520)),
            resumed + 480
        );
    }
}
