//! Explicit Windows process-loopback audio capture. The application supplies the
//! selected game PID or explicitly selects system playback excluding Noise.
use anyhow::{Context, Result, anyhow, ensure};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[cfg(feature = "opus-audio")]
use crate::share_bridge::PauseGate;

pub mod endpoint;
mod loopback;

pub const SAMPLE_RATE: u32 = 48_000;
pub const FRAMES_PER_PACKET: usize = 480;
pub const CHANNELS: usize = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    /// Include the explicitly selected process and its descendants.
    ProcessTree(u32),
    /// All system playback except this Noise process and its descendants.
    SystemExceptNoise,
    /// All system playback except the given process and its descendants:
    /// a capture helper excludes the Noise app that launched it, whose
    /// tree plays the call.
    SystemExceptTree(u32),
}

#[derive(Clone, Debug)]
pub struct PcmFrame {
    /// Interleaved left/right, signed PCM16, 480 stereo frames.
    pub samples: [i16; FRAMES_PER_PACKET * CHANNELS],
    /// Source sample clock, including gaps reported by the device and dropped blocks.
    pub first_frame: u64,
    /// Windows QPC in 100 ns units, at the first sample.
    pub qpc_100ns: Option<u64>,
    pub discontinuity: bool,
}

pub struct Capture {
    rx: mpsc::Receiver<PcmFrame>,
    stop: Arc<AtomicBool>,
    dropped: Arc<AtomicU64>,
    worker: Option<thread::JoinHandle<Result<()>>>,
}

/// How [`Capture::open_until`]'s wait for the worker's readiness ended.
#[derive(Debug, PartialEq, Eq)]
enum Started {
    Ready,
    /// The worker ended before it was ready (its error is in its join).
    Failed,
    Cancelled,
}

/// Wait for the capture worker's readiness, giving up once `cancelled`
/// (checked every 10 ms).
fn wait_started(started: &mpsc::Receiver<()>, cancelled: &dyn Fn() -> bool) -> Started {
    loop {
        if cancelled() {
            return Started::Cancelled;
        }
        match started.recv_timeout(Duration::from_millis(10)) {
            Ok(()) => return Started::Ready,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Started::Failed,
        }
    }
}

impl Capture {
    pub fn open(source: Source) -> Result<Self> {
        Self::open_until(source, &|| false)
    }

    /// [`Capture::open`] that gives up once `cancelled`: the worker is told
    /// to stop (its activation wait sees it within 10 ms) and joined, so
    /// nothing of the capture outlives the call (WP14 round 2).
    pub fn open_until(source: Source, cancelled: &dyn Fn() -> bool) -> Result<Self> {
        ensure!(
            source != Source::ProcessTree(0) && source != Source::SystemExceptTree(0),
            "select a valid game process"
        );
        // 160 ms of bounded buffering prevents game CPU spikes from dropping
        // 10 ms stereo frames before the Opus encoder reads them.
        let (tx, rx) = mpsc::sync_channel(16);
        let (ready, started) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicU64::new(0));
        let worker = thread::Builder::new()
            .name("noise-loopback".into())
            .spawn({
                let stop = stop.clone();
                let dropped = dropped.clone();
                move || loopback::run(source, tx, ready, &stop, &dropped)
            })?;
        // A failed worker drops the readiness sender and returns its original error.
        let mut capture = Self {
            rx,
            stop,
            dropped,
            worker: Some(worker),
        };
        match wait_started(&started, cancelled) {
            Started::Ready => Ok(capture),
            Started::Failed => {
                capture.join()?;
                anyhow::bail!("loopback ended during startup")
            }
            Started::Cancelled => {
                // Drop stops the worker and joins it.
                drop(capture);
                anyhow::bail!("audio capture cancelled")
            }
        }
    }

    pub fn recv_timeout(&mut self, timeout: Duration) -> Result<Option<PcmFrame>> {
        match self.rx.recv_timeout(timeout) {
            Ok(frame) => Ok(Some(frame)),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.join()?;
                anyhow::bail!("loopback source closed")
            }
        }
    }

    pub fn dropped_packets(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    fn join(&mut self) -> Result<()> {
        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_| anyhow!("loopback worker panicked"))??;
        }
        Ok(())
    }

    pub fn stop(mut self) -> Result<()> {
        self.stop.store(true, Ordering::Release);
        self.join()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.join();
    }
}

/// Capture stereo for one authenticated video until it ends or `stop` resolves.
/// Use `SystemExceptNoise` in the process that owns the application's playback tree.
/// Returns the number of device packets dropped before encoding.
#[cfg(feature = "opus-audio")]
pub async fn publish_game(
    login: &crate::client::Login,
    channel: i64,
    track: u8,
    video: crate::client::playback::Publication,
    input: Source,
    stop: impl Future<Output = ()>,
) -> Result<u64> {
    publish_game_bound(login, channel, track, video, input, stop, None).await
}

/// [`publish_game`], signalling `bound` once the audio track is joined and
/// the capture is open: from then on the binding is live. A start that
/// fails before drops `bound` unsignalled.
#[cfg(feature = "opus-audio")]
pub async fn publish_game_bound(
    login: &crate::client::Login,
    channel: i64,
    track: u8,
    video: crate::client::playback::Publication,
    input: Source,
    stop: impl Future<Output = ()>,
    bound: Option<tokio::sync::oneshot::Sender<()>>,
) -> Result<u64> {
    let (_feeds, feed) = mpsc::channel();
    publish_game_live(login, channel, track, video, Feed::Open(input), stop, bound, feed).await
}

/// What a live game-audio binding plays ([`publish_game_live`]).
pub enum Feed<C = Capture> {
    /// Open this source and send it.
    Open(Source),
    /// Send this capture, opened beforehand (a live change prepares its
    /// audio before it commits).
    Capture(C),
    /// Keep the binding and send nothing: the old audio is held silent
    /// while a live change switches the picture.
    Hold,
}

/// Transient backoff when re-binding a share's reserved audio track right
/// after a previous audio connection closed (e.g. a rapid app switch or
/// game -> client handover before the host finishes processing CONNECTION_CLOSE).
#[cfg(feature = "opus-audio")]
const TRACK_BUSY_RETRIES: [Duration; 5] = [
    Duration::from_millis(50),
    Duration::from_millis(100),
    Duration::from_millis(150),
    Duration::from_millis(250),
    Duration::from_millis(350),
];

#[cfg(feature = "opus-audio")]
async fn open_game_with_retry<T, F, Fut>(
    mut stop: std::pin::Pin<&mut impl Future<Output = ()>>,
    mut open: F,
) -> Result<Option<T>>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let mut attempt = 0;
    loop {
        let joined = tokio::select! {
            _ = &mut stop => return Ok(None),
            joined = open() => joined,
        };
        match joined {
            Ok(sender) => return Ok(Some(sender)),
            Err(err)
                if err.is::<crate::client::publish::TrackBusy>()
                    && attempt < TRACK_BUSY_RETRIES.len() =>
            {
                let delay = TRACK_BUSY_RETRIES[attempt];
                attempt += 1;
                tokio::select! {
                    _ = &mut stop => return Ok(None),
                    () = tokio::time::sleep(delay) => {}
                }
            }
            Err(err) => return Err(err),
        }
    }
}

/// [`publish_game_bound`] whose audio can change while the binding (the
/// lane joined for `video`) stays: it starts with `first`, and each
/// [`Feed`] received on `feeds` replaces what it sends. The timestamps
/// continue across a replacement on the wall clock ([`Restamp`]).
#[cfg(feature = "opus-audio")]
#[allow(clippy::too_many_arguments)]
pub async fn publish_game_live(
    login: &crate::client::Login,
    channel: i64,
    track: u8,
    video: crate::client::playback::Publication,
    first: Feed,
    stop: impl Future<Output = ()>,
    bound: Option<tokio::sync::oneshot::Sender<()>>,
    feeds: mpsc::Receiver<Feed>,
) -> Result<u64> {
    publish_game_live_gated(
        login,
        channel,
        track,
        video,
        first,
        stop,
        bound,
        feeds,
        PauseGate::default(),
    )
    .await
}

/// [`publish_game_live`] with the same submission gate as the video track.
#[cfg(feature = "opus-audio")]
#[allow(clippy::too_many_arguments)]
pub async fn publish_game_live_gated(
    login: &crate::client::Login,
    channel: i64,
    track: u8,
    video: crate::client::playback::Publication,
    first: Feed,
    stop: impl Future<Output = ()>,
    bound: Option<tokio::sync::oneshot::Sender<()>>,
    feeds: mpsc::Receiver<Feed>,
    gate: PauseGate,
) -> Result<u64> {
    tokio::pin!(stop);
    let Some(sender) = open_game_with_retry(stop.as_mut(), || {
        crate::client::audio::Publisher::open_game(login, channel, track, video)
    })
    .await?
    else {
        return Ok(0);
    };
    drive_game_lane(sender, first, stop, bound, feeds, Capture::open_until, gate).await
}

/// The lane a game-audio binding sends on: the published audio track
/// ([`crate::client::audio::Publisher`]). Dropping it leaves the lane.
#[cfg(feature = "opus-audio")]
trait GameLane: Send + 'static {
    fn game_active(&self) -> Result<bool>;
    fn send(&mut self, first_sample: u64, pcm: &[i16], gate: &PauseGate, epoch: u64) -> Result<()>;
}

#[cfg(feature = "opus-audio")]
impl GameLane for crate::client::audio::Publisher {
    fn game_active(&self) -> Result<bool> {
        crate::client::audio::Publisher::game_active(self)
    }

    fn send(&mut self, first_sample: u64, pcm: &[i16], gate: &PauseGate, epoch: u64) -> Result<()> {
        self.send_gated(first_sample, pcm, Some((gate, epoch)))
    }
}

/// The audio a binding sends ([`Capture`]).
#[cfg(feature = "opus-audio")]
trait PcmSource: Send + 'static {
    fn recv_timeout(&mut self, timeout: Duration) -> Result<Option<PcmFrame>>;
    fn dropped_packets(&self) -> u64;
    fn stop(self) -> Result<()>;
}

#[cfg(feature = "opus-audio")]
impl PcmSource for Capture {
    fn recv_timeout(&mut self, timeout: Duration) -> Result<Option<PcmFrame>> {
        Capture::recv_timeout(self, timeout)
    }

    fn dropped_packets(&self) -> u64 {
        Capture::dropped_packets(self)
    }

    fn stop(self) -> Result<()> {
        Capture::stop(self)
    }
}

/// Send `first`, then each [`Feed`] from `feeds`, on `lane` until the share
/// ends or `stop` resolves. The sending runs on a blocking thread that owns
/// the lane; `open` opens a source and gives up once its `cancelled`
/// reports true. A stop (or the drop of this future, as the helper's
/// cleanup timeout does) cancels everything in that thread, a capture open
/// in progress included, so the thread ends and drops the lane promptly
/// instead of after the open's own activation wait (WP14 round 2: the open
/// could not see the cancellation and kept the lane up to 10 s).
#[cfg(feature = "opus-audio")]
async fn drive_game_lane<L, C, O>(
    mut lane: L,
    first: Feed<C>,
    stop: impl Future<Output = ()>,
    mut bound: Option<tokio::sync::oneshot::Sender<()>>,
    feeds: mpsc::Receiver<Feed<C>>,
    open_source: O,
    gate: PauseGate,
) -> Result<u64>
where
    L: GameLane,
    C: PcmSource,
    O: Fn(Source, &dyn Fn() -> bool) -> Result<C> + Send + 'static,
{
    tokio::pin!(stop);
    // Dropping the calling future also stops the capture thread while its
    // external cancellation source and video session might still be alive.
    let (active, cancelled) = mpsc::channel::<()>();
    let mut worker = tokio::task::spawn_blocking(move || {
        let active = || matches!(cancelled.try_recv(), Err(mpsc::TryRecvError::Empty));
        let is_paused = || gate.is_paused();
        if !active() || !lane.game_active()? {
            return Ok(0);
        }
        let open = |feed: Feed<C>| -> Result<Option<C>> {
            Ok(match feed {
                Feed::Open(source) => Some(open_source(source, &|| !active())?),
                Feed::Capture(capture) => Some(capture),
                Feed::Hold => None,
            })
        };
        let mut capture = open(first)?;
        if let Some(bound) = bound.take() {
            let _ = bound.send(());
        }
        let mut dropped = 0;
        let mut stamps = Restamp::default();
        let mut pending = None;
        let mut was_paused = is_paused();
        while active() && lane.game_active()? {
            while let Some(feed) = pending.take().or_else(|| feeds.try_recv().ok()) {
                if let Some(old) = capture.take() {
                    dropped += old.dropped_packets();
                    let _ = old.stop();
                }
                capture = open(feed)?;
                stamps.rebase();
            }
            let Some(current) = capture.as_mut() else {
                if is_paused() {
                    was_paused = true;
                }
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            let epoch = gate.epoch();
            let read = current.recv_timeout(Duration::from_millis(20));
            // A switch can land during the blocking read. Neither the old
            // samples nor an exit error belongs to the new source.
            pending = feeds.try_recv().ok();
            if pending.is_some() {
                continue;
            }
            // A whole pause/resume can fit inside a single blocking read.
            if !gate.allows(epoch) {
                was_paused = true;
                let _ = read;
                continue;
            }
            if was_paused {
                stamps.rebase();
                was_paused = false;
            }
            if let Some(pcm) = read?
                && active()
                && gate.allows(epoch)
                && let Err(error) = lane.send(
                    stamps.stamp(pcm.first_frame, Instant::now()), &pcm.samples, &gate, epoch,
                )
            {
                if !lane.game_active()? {
                    break;
                }
                return Err(error);
            }
        }
        if let Some(capture) = capture {
            dropped += capture.dropped_packets();
            capture.stop()?;
        }
        Ok(dropped)
    });
    tokio::select! {
        joined = &mut worker => joined?,
        _ = &mut stop => { drop(active); worker.await? }
    }
}

/// The sample timeline of one game-audio binding across replaced
/// captures. Each capture counts samples from its own origin; after a
/// replacement the binding's timeline continues from its last packet plus
/// the wall-clock time since, so receivers neither discard the new audio as
/// old nor play it early.
#[derive(Debug, Default)]
#[cfg_attr(not(feature = "opus-audio"), allow(dead_code))]
struct Restamp {
    offset: u64,
    /// The sample after the last packet sent, and when it was sent.
    next: Option<(u64, Instant)>,
    rebase: bool,
}

#[cfg_attr(not(feature = "opus-audio"), allow(dead_code))]
impl Restamp {
    fn rebase(&mut self) {
        self.rebase = true;
    }

    fn stamp(&mut self, first: u64, now: Instant) -> u64 {
        if std::mem::take(&mut self.rebase)
            && let Some((next, at)) = self.next
        {
            let elapsed = now.saturating_duration_since(at).as_micros() as u64;
            let target = next + elapsed * u64::from(SAMPLE_RATE) / 1_000_000;
            self.offset = target.wrapping_sub(first);
        }
        let stamp = first.wrapping_add(self.offset);
        self.next = Some((stamp + FRAMES_PER_PACKET as u64, now));
        stamp
    }
}

#[derive(Default)]
struct Packetizer {
    partial: Vec<i16>,
    next_device: Option<u64>,
    captured: u64,
    next_qpc: Option<u64>,
    first: u64,
    qpc: Option<u64>,
    gap: bool,
}

impl Packetizer {
    fn push(
        &mut self,
        samples: Option<&[i16]>,
        count: usize,
        device: u64,
        qpc: Option<u64>,
        gap: bool,
        mut emit: impl FnMut(PcmFrame) -> bool,
    ) {
        // The process-loopback virtual device on some Windows builds reports
        // zero for every device position, even as the QPC clock advances.
        let clock_gap = self
            .next_qpc
            .zip(qpc)
            .is_some_and(|(expected, actual)| expected.abs_diff(actual) > 20_000);
        if gap || clock_gap || self.next_device.is_some_and(|p| p != device) {
            // Keep RTP on the source timeline after the selected game stops
            // rendering audio for a while. Otherwise a receiver which already
            // concealed the interval can discard resumed packets as too old.
            let skipped = self
                .next_device
                .filter(|_| device != 0)
                .map(|expected| device.saturating_sub(expected))
                .or_else(|| {
                    self.next_qpc.zip(qpc).map(|(expected, actual)| {
                        (u128::from(actual.saturating_sub(expected)) * u128::from(SAMPLE_RATE))
                            .div_ceil(10_000_000) as u64
                    })
                })
                .unwrap_or(0);
            self.captured = self.captured.saturating_add(skipped);
            self.partial.clear();
            self.gap = true;
        }
        let mut offset = 0;
        while offset < count {
            if self.partial.is_empty() {
                self.first = self.captured + offset as u64;
                self.qpc = qpc.map(|t| t + offset as u64 * 10_000_000 / u64::from(SAMPLE_RATE));
            }
            let take = (FRAMES_PER_PACKET - self.partial.len() / CHANNELS).min(count - offset);
            if let Some(raw) = samples {
                self.partial
                    .extend_from_slice(&raw[offset * CHANNELS..(offset + take) * CHANNELS]);
            } else {
                self.partial.resize(self.partial.len() + take * CHANNELS, 0);
            }
            offset += take;
            if self.partial.len() == FRAMES_PER_PACKET * CHANNELS {
                let frame = PcmFrame {
                    samples: self.partial[..].try_into().expect("complete stereo frame"),
                    first_frame: self.first,
                    qpc_100ns: self.qpc,
                    discontinuity: self.gap,
                };
                self.gap = !emit(frame);
                self.partial.clear();
            }
        }
        self.next_device = (device != 0).then_some(device + count as u64);
        self.captured += count as u64;
        self.next_qpc = qpc.map(|t| t + count as u64 * 10_000_000 / u64::from(SAMPLE_RATE));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WP14 round 2, blocker 10: the readiness wait gives up once cancelled.
    #[test]
    fn a_cancelled_open_stops_waiting_for_the_worker() {
        let (_ready, started) = mpsc::channel::<()>();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            flag.store(true, Ordering::SeqCst);
        });
        let begun = Instant::now();
        let ended = wait_started(&started, &|| cancel.load(Ordering::SeqCst));
        canceller.join().unwrap();
        assert_eq!(ended, Started::Cancelled);
        assert!(begun.elapsed() < Duration::from_secs(1), "{:?}", begun.elapsed());
        let (ready, started) = mpsc::channel::<()>();
        ready.send(()).unwrap();
        assert_eq!(wait_started(&started, &|| false), Started::Ready);
        drop(ready);
        assert_eq!(wait_started(&started, &|| false), Started::Failed);
    }
    #[test]
    fn packetizes_silence_timestamps_gaps_and_backpressure() {
        let mut p = Packetizer::default();
        let mut received = vec![];
        p.push(Some(&[57; 240]), 120, 20, Some(100), false, |_| panic!());
        p.push(None, 840, 140, Some(25100), false, |f| {
            received.push(f);
            false
        });
        assert_eq!(received.len(), 2);
        assert_eq!(
            (received[0].first_frame, received[0].qpc_100ns),
            (0, Some(100))
        );
        assert_eq!(
            (received[1].first_frame, received[1].qpc_100ns),
            (480, Some(100100))
        );
        assert_eq!(received[0].samples[239], 57);
        assert_eq!(received[0].samples[240], 0);
        assert!(received[1].discontinuity);
        p.push(None, 80, 980, None, false, |_| panic!());
        p.push(None, 480, 3010, None, true, |f| {
            assert!(f.discontinuity);
            assert_eq!(f.first_frame, 2990);
            true
        });
    }

    /// WP14 round 2, blocker 10. A lane only one binding can hold at a time,
    /// like the share's audio track.
    #[cfg(feature = "opus-audio")]
    struct FakeLane(Arc<AtomicBool>);

    #[cfg(feature = "opus-audio")]
    impl FakeLane {
        fn take(taken: &Arc<AtomicBool>) -> Option<Self> {
            (!taken.swap(true, Ordering::SeqCst)).then(|| Self(taken.clone()))
        }
    }

    #[cfg(feature = "opus-audio")]
    impl Drop for FakeLane {
        fn drop(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }
    }

    #[cfg(feature = "opus-audio")]
    impl GameLane for FakeLane {
        fn game_active(&self) -> Result<bool> {
            Ok(true)
        }

        fn send(&mut self, _: u64, _: &[i16], _: &PauseGate, _: u64) -> Result<()> {
            Ok(())
        }
    }

    #[cfg(feature = "opus-audio")]
    struct FakePcm;

    #[cfg(feature = "opus-audio")]
    impl PcmSource for FakePcm {
        fn recv_timeout(&mut self, timeout: Duration) -> Result<Option<PcmFrame>> {
            thread::sleep(timeout);
            Ok(None)
        }

        fn dropped_packets(&self) -> u64 {
            0
        }

        fn stop(self) -> Result<()> {
            Ok(())
        }
    }

    /// A capture open held on a gate that never opens, as a slow Windows
    /// activation is (up to 10 s), which gives up once cancelled the way
    /// [`Capture::open_until`] does. `opening` is true while it runs.
    #[cfg(feature = "opus-audio")]
    fn gated_open(
        opening: Arc<AtomicBool>,
        gate: mpsc::Receiver<()>,
    ) -> impl Fn(Source, &dyn Fn() -> bool) -> Result<FakePcm> + Send + 'static {
        let gate = std::sync::Mutex::new(gate);
        move |_, cancelled| {
            opening.store(true, Ordering::SeqCst);
            let gate = gate.lock().unwrap();
            let opened = loop {
                if cancelled() {
                    break Err(anyhow!("audio capture cancelled"));
                }
                match gate.recv_timeout(Duration::from_millis(10)) {
                    Ok(()) => break Ok(FakePcm),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        break Err(anyhow!("gate closed"));
                    }
                }
            };
            opening.store(false, Ordering::SeqCst);
            opened
        }
    }

    /// The helper's cleanup bound (`AUDIO_STOP` in `share_native`).
    #[cfg(feature = "opus-audio")]
    const CLEANUP: Duration = Duration::from_secs(2);

    #[cfg(feature = "opus-audio")]
    async fn until_true(within: Duration, done: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + within;
        while !done() {
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        true
    }

    /// WP14 round 2, blocker 10. A binding stopped (or dropped by the
    /// helper's cleanup timeout) while its capture open is held past every
    /// deadline ends within the cleanup bound: the open gives up, the
    /// blocking job ends, and a new binding can take the same lane.
    #[cfg(feature = "opus-audio")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stop_during_a_held_capture_open_frees_the_lane() {
        for dropped_by_timeout in [false, true] {
            let taken = Arc::new(AtomicBool::new(false));
            let lane = FakeLane::take(&taken).expect("a free lane");
            let opening = Arc::new(AtomicBool::new(false));
            let (_gate, gate) = mpsc::channel::<()>();
            let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
            let (_feeds, feeds) = mpsc::channel::<Feed<FakePcm>>();
            let mut run = Box::pin(drive_game_lane(
                lane,
                Feed::Open(Source::SystemExceptNoise),
                async move {
                    let _ = stopped.await;
                },
                None,
                feeds,
                gated_open(opening.clone(), gate),
                PauseGate::default(),
            ));
            let started = tokio::time::timeout(CLEANUP, async {
                tokio::select! {
                    ended = &mut run => panic!("the binding ended first: {ended:?}"),
                    true = until_true(CLEANUP, || opening.load(Ordering::SeqCst)) => true,
                }
            })
            .await;
            assert_eq!(started.ok(), Some(true), "the capture open never began");
            let begun = Instant::now();
            if dropped_by_timeout {
                // `stop_audio_within` past its limit: the future is dropped.
                drop(run);
            } else {
                let _ = stop.send(());
                let ended = tokio::time::timeout(CLEANUP, &mut run).await;
                assert!(ended.is_ok(), "the binding did not end within the cleanup bound");
            }
            assert!(
                until_true(CLEANUP, || !opening.load(Ordering::SeqCst)).await,
                "the capture open still runs (dropped: {dropped_by_timeout})"
            );
            assert!(
                until_true(CLEANUP, || FakeLane::take(&taken).is_some()).await,
                "a new binding cannot take the lane (dropped: {dropped_by_timeout})"
            );
            assert!(begun.elapsed() < CLEANUP, "{:?}", begun.elapsed());
        }
    }

    // A Hold may arrive while the old process has a read in flight. Its
    // last buffer or exit error must not cross into the new picture.
    #[cfg(feature = "opus-audio")]
    #[tokio::test]
    async fn switch_discards_in_flight_pcm_and_old_process_exit() {
        struct Lane(mpsc::Sender<(u64, i16)>, bool);
        impl GameLane for Lane {
            fn game_active(&self) -> Result<bool> {
                Ok(!self.1)
            }
            fn send(&mut self, stamp: u64, pcm: &[i16], _: &PauseGate, _: u64) -> Result<()> {
                self.0.send((stamp, pcm[0]))?;
                self.1 = pcm[0] == 3;
                Ok(())
            }
        }
        struct Generated {
            switch: Option<mpsc::Sender<Feed<Self>>>,
            next: i16,
            exit: bool,
        }
        impl PcmSource for Generated {
            fn recv_timeout(&mut self, _: Duration) -> Result<Option<PcmFrame>> {
                let value = self.next;
                self.next += 1;
                if value == 2 {
                    let switch = self.switch.take().unwrap();
                    switch.send(Feed::Hold).unwrap();
                    switch.send(Feed::Capture(Self { switch: None, next: 3, exit: false })).unwrap();
                    ensure!(!self.exit, "old process exited");
                }
                Ok(Some(PcmFrame {
                    samples: [value; FRAMES_PER_PACKET * CHANNELS],
                    first_frame: if value == 2 { FRAMES_PER_PACKET as u64 } else { 0 },
                    qpc_100ns: None,
                    discontinuity: false,
                }))
            }
            fn dropped_packets(&self) -> u64 {
                0
            }
            fn stop(self) -> Result<()> {
                Ok(())
            }
        }
        for exit in [false, true] {
            let (send, received) = mpsc::channel();
            let (switch, feeds) = mpsc::channel();
            drive_game_lane(
                Lane(send, false),
                Feed::Capture(Generated { switch: Some(switch), next: 1, exit }),
                std::future::pending(),
                None,
                feeds,
                |_, _| unreachable!(),
                PauseGate::default(),
            ).await.unwrap();
            let frames: Vec<_> = received.into_iter().collect();
            assert_eq!(frames.iter().map(|(_, sample)| *sample).collect::<Vec<_>>(), [1, 3]);
            assert!(frames[1].0 >= FRAMES_PER_PACKET as u64);
        }
    }

    /// N1b B1: the shared pause gate blocks `lane.send` both when set
    /// before startup/announcement and when a source switch installs a new
    /// capture while paused. Fails without the `lane.send` gate.
    #[cfg(feature = "opus-audio")]
    #[tokio::test]
    async fn pause_gate_blocks_audio_on_startup_and_mid_switch_until_resumed() {
        struct CountingLane {
            sent: Arc<std::sync::Mutex<Vec<(u64, i16)>>>,
            paused_at_send: Arc<AtomicBool>,
        }
        impl GameLane for CountingLane {
            fn game_active(&self) -> Result<bool> {
                Ok(true)
            }
            fn send(&mut self, first_sample: u64, pcm: &[i16], gate: &PauseGate, epoch: u64) -> Result<()> {
                if !gate.allows(epoch) {
                    self.paused_at_send.store(true, Ordering::SeqCst);
                }
                self.sent.lock().unwrap().push((first_sample, pcm[0]));
                Ok(())
            }
        }
        struct StreamSrc {
            tag: i16,
            frame: u64,
        }
        impl PcmSource for StreamSrc {
            fn recv_timeout(&mut self, _: Duration) -> Result<Option<PcmFrame>> {
                let f = self.frame;
                self.frame += FRAMES_PER_PACKET as u64;
                thread::sleep(Duration::from_millis(5));
                Ok(Some(PcmFrame {
                    samples: [self.tag; FRAMES_PER_PACKET * CHANNELS],
                    first_frame: f,
                    qpc_100ns: None,
                    discontinuity: false,
                }))
            }
            fn dropped_packets(&self) -> u64 {
                0
            }
            fn stop(self) -> Result<()> {
                Ok(())
            }
        }

        // Case 1: Paused before audio binds/starts with Feed::Open -> zero packets sent.
        let gate = PauseGate::new(true);
        let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
        let paused_at_send = Arc::new(AtomicBool::new(false));
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let (bound_tx, bound_rx) = tokio::sync::oneshot::channel::<()>();
        let (feeds_tx, feeds_rx) = mpsc::channel();
        let lane = CountingLane {
            sent: sent.clone(),
            paused_at_send: paused_at_send.clone(),
        };
        let handle = tokio::spawn(drive_game_lane(
            lane,
            Feed::Open(Source::ProcessTree(1)),
            async move { let _ = stop_rx.await; },
            Some(bound_tx),
            feeds_rx,
            |_, _| Ok(StreamSrc { tag: 10, frame: 0 }),
            gate.clone(),
        ));
        bound_rx.await.unwrap();
        tokio::time::sleep(Duration::from_millis(45)).await;
        assert!(
            sent.lock().unwrap().is_empty(),
            "zero audio packets may leave while paused before announcement"
        );

        // Case 2: Source switch installs a new Capture while paused -> still zero packets.
        feeds_tx.send(Feed::Capture(StreamSrc { tag: 20, frame: 0 })).unwrap();
        tokio::time::sleep(Duration::from_millis(45)).await;
        assert!(
            sent.lock().unwrap().is_empty(),
            "a source switch installed while paused must not send any packet"
        );

        // Unpause -> packets from the new source flow cleanly.
        assert!(gate.request(1, false));
        assert!(gate.resume(1));
        tokio::time::sleep(Duration::from_millis(60)).await;
        let _ = stop_tx.send(());
        handle.await.unwrap().unwrap();
        assert!(!paused_at_send.load(Ordering::SeqCst));
        let captured = sent.lock().unwrap();
        assert!(!captured.is_empty(), "audio resumes once gate clears");
        assert!(captured.iter().all(|(_, tag)| *tag == 20));
    }

    #[test]
    fn a_replaced_capture_continues_the_binding_timeline() {
        let t0 = Instant::now();
        let mut stamps = Restamp::default();
        assert_eq!(stamps.stamp(0, t0), 0);
        assert_eq!(stamps.stamp(480, t0 + Duration::from_millis(10)), 480);
        // Held silent for 90 ms, then a new capture counting from its own 0.
        stamps.rebase();
        let at = stamps.stamp(0, t0 + Duration::from_millis(100));
        assert_eq!(at, 960 + 90 * 48, "continues after the gap, never backwards");
        assert_eq!(stamps.stamp(480, t0 + Duration::from_millis(110)), at + 480);
        // A first capture without a predecessor keeps its own clock.
        let mut fresh = Restamp::default();
        fresh.rebase();
        assert_eq!(fresh.stamp(7_000, t0), 7_000);
    }

    #[test]
    fn resumed_virtual_capture_preserves_the_rtp_gap() {
        let mut packetizer = Packetizer::default();
        let mut frames = Vec::new();
        for time in [100_000, 200_000, 1_200_000] {
            packetizer.push(None, 480, 0, Some(time), false, |frame| {
                frames.push((frame.first_frame, frame.discontinuity));
                true
            });
        }
        assert_eq!(frames, [(0, false), (480, false), (5280, true)]);
    }

    #[cfg(feature = "opus-audio")]
    #[tokio::test]
    async fn open_game_with_retry_recovers_transient_track_busy_and_honors_stop() {
        let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = attempts.clone();
        let stop = std::future::pending::<()>();
        tokio::pin!(stop);
        let value = open_game_with_retry(stop, move || {
            let n = counter.fetch_add(1, Ordering::SeqCst);
            async move {
                if n < 2 {
                    Err(anyhow!(crate::client::publish::TrackBusy).context("open game audio"))
                } else {
                    Ok(42usize)
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(value, Some(42));
        assert_eq!(attempts.load(Ordering::SeqCst), 3);

        // Non-busy error fails immediately without retry.
        let attempts2 = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter2 = attempts2.clone();
        let stop2 = std::future::pending::<()>();
        tokio::pin!(stop2);
        let err = open_game_with_retry(stop2, move || {
            counter2.fetch_add(1, Ordering::SeqCst);
            async { Err::<usize, _>(anyhow!("forbidden")) }
        })
        .await
        .unwrap_err();
        assert!(err.to_string().contains("forbidden"));
        assert_eq!(attempts2.load(Ordering::SeqCst), 1);

        // Stop cancels backoff immediately.
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let stop3 = async move {
            let _ = rx.await;
        };
        tokio::pin!(stop3);
        let tx = std::sync::Mutex::new(Some(tx));
        let cancelled = open_game_with_retry(stop3, || {
            if let Some(tx) = tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            async { Err::<usize, _>(crate::client::publish::TrackBusy.into()) }
        })
        .await
        .unwrap();
        assert_eq!(cancelled, None);
    }
}

#[cfg(test)]
mod smoke {
    use super::*;
    use std::f64::consts::TAU;
    use std::time::Instant;

    #[link(name = "winmm")]
    unsafe extern "system" {
        fn PlaySoundW(sound: *const u8, module: *const std::ffi::c_void, flags: u32) -> i32;
    }

    fn tone(i: usize, frequency: f64) -> f64 {
        (TAU * frequency * (i as f64) / f64::from(SAMPLE_RATE)).sin()
    }

    fn fixture(tones: [f64; 2]) -> Vec<u8> {
        let n = SAMPLE_RATE as usize;
        let bytes = (n * 4) as u32;
        let mut wave = Vec::new();
        wave.extend(b"RIFF");
        wave.extend((36 + bytes).to_le_bytes());
        wave.extend(b"WAVEfmt ");
        wave.extend(16u32.to_le_bytes());
        wave.extend(1u16.to_le_bytes());
        wave.extend(2u16.to_le_bytes());
        wave.extend(SAMPLE_RATE.to_le_bytes());
        wave.extend((4 * SAMPLE_RATE).to_le_bytes());
        wave.extend(4u16.to_le_bytes());
        wave.extend(16u16.to_le_bytes());
        wave.extend(b"data");
        wave.extend(bytes.to_le_bytes());
        for i in 0..n {
            for hz in tones {
                wave.extend(((tone(i, hz) * 300.) as i16).to_le_bytes());
            }
        }
        wave
    }
    fn power(pcm: &[i16], channel: usize, hz: f64) -> f64 {
        let mut re = 0.;
        let mut im = 0.;
        for (i, pair) in pcm.chunks_exact(2).enumerate() {
            let phase = TAU * hz * i as f64 / f64::from(SAMPLE_RATE);
            re += f64::from(pair[channel]) * phase.cos();
            im += f64::from(pair[channel]) * phase.sin();
        }
        (re * re + im * im) / (FRAMES_PER_PACKET as f64).powi(2)
    }

    #[test]
    #[ignore = "requires Windows process-loopback support and plays one quiet synthetic stereo tone"]
    fn capture_only_this_test_process() -> Result<()> {
        let mut capture = Capture::open(Source::ProcessTree(std::process::id()))?;
        let wave = fixture([700., 1300.]);
        // SND_MEMORY | SND_ASYNC | SND_NODEFAULT. Stop before freeing the
        // borrowed waveform, including when readback returns an error.
        ensure!(
            unsafe { PlaySoundW(wave.as_ptr(), std::ptr::null(), 7) } != 0,
            "cannot play the synthetic fixture"
        );
        struct Stop;
        impl Drop for Stop {
            fn drop(&mut self) {
                unsafe { PlaySoundW(std::ptr::null(), std::ptr::null(), 0) };
            }
        }
        let _stop = Stop;
        let until = Instant::now() + Duration::from_secs(3);
        let mut matched = 0;
        let mut previous: Option<(u64, u64)> = None;
        while Instant::now() < until && matched < 20 {
            if let Some(frame) = capture.recv_timeout(Duration::from_millis(100))? {
                let l = power(&frame.samples, 0, 700.);
                let r = power(&frame.samples, 1, 1300.);
                if l > 4.
                    && r > 4.
                    && l > 8. * power(&frame.samples, 0, 1300.)
                    && r > 8. * power(&frame.samples, 1, 700.)
                {
                    let clock = frame
                        .qpc_100ns
                        .context("no Windows audio clock on a matched packet")?;
                    if let Some((sample, time)) = previous {
                        ensure!(
                            frame.first_frame >= sample + FRAMES_PER_PACKET as u64 && clock > time,
                            "loopback capture clock failed to advance: {sample}/{time} -> {}/{clock}",
                            frame.first_frame
                        );
                    }
                    previous = Some((frame.first_frame, clock));
                    matched += 1;
                }
            }
        }
        capture.stop()?;
        ensure!(
            matched >= 20,
            "only {matched} process-owned stereo blocks matched"
        );
        Ok(())
    }
    #[test]
    #[ignore = "subprocess helper for selected_process_isolated_from_sibling"]
    fn fixture_player() -> Result<()> {
        use std::io::{Read, Write};
        let Ok(which) = std::env::var("NOISE_LOOPBACK_TEST_CHILD") else {
            return Ok(());
        };
        let tones = match which.as_str() {
            "selected" => [700., 1300.],
            "sibling" => [1100., 1700.],
            _ => anyhow::bail!("invalid fixture"),
        };
        let wave = fixture(tones);
        ensure!(
            unsafe { PlaySoundW(wave.as_ptr(), std::ptr::null(), 15) } != 0,
            "play child fixture"
        );
        // Tell the parent playback was enabled; child lifetime caps playback.
        println!("fixture-ready");
        std::io::stdout().flush()?;
        let mut b = [0];
        let _ = std::io::stdin().read(&mut b);
        unsafe { PlaySoundW(std::ptr::null(), std::ptr::null(), 0) };
        Ok(())
    }

    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    struct Player(Child, Option<BufReader<std::process::ChildStdout>>);
    impl Drop for Player {
        fn drop(&mut self) {
            drop(self.0.stdin.take());
            let _ = self.0.wait();
        }
    }
    fn player(role: &str) -> Result<Player> {
        let mut child = Player(
            Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "native_audio::smoke::fixture_player",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("NOISE_LOOPBACK_TEST_CHILD", role)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?,
            None,
        );
        let stdout = child.0.stdout.take().unwrap();
        child.1 = Some(BufReader::new(stdout));
        ensure!(
            child
                .1
                .as_mut()
                .unwrap()
                .lines()
                .map_while(|s| s.ok())
                .any(|s| s.contains("fixture-ready")),
            "fixture subprocess did not start playback"
        );
        Ok(child)
    }
    #[test]
    #[ignore = "plays two quiet stereo fixtures and checks process-tree isolation"]
    fn selected_process_isolated_from_sibling() -> Result<()> {
        let chosen = player("selected")?;
        let _other = player("sibling")?;
        let mut capture = Capture::open(Source::ProcessTree(chosen.0.id()))?;
        let until = Instant::now() + Duration::from_secs(3);
        let mut matched = 0;
        while Instant::now() < until && matched < 20 {
            if let Some(frame) = capture.recv_timeout(Duration::from_millis(50))? {
                let l = power(&frame.samples, 0, 700.);
                let r = power(&frame.samples, 1, 1300.);
                if l > 4. && r > 4. {
                    ensure!(
                        l > 20. * power(&frame.samples, 0, 1100.)
                            && r > 20. * power(&frame.samples, 1, 1700.),
                        "unselected sibling tones leaked"
                    );
                    matched += 1;
                }
            }
        }
        ensure!(matched == 20, "only {matched} selected stereo packets");
        capture.stop()
    }
    #[cfg(feature = "opus-audio")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "signed-in container and synthetic stereo playback; run scripts/test-process-audio.py"]
    async fn signed_in_process_game_audio() -> Result<()> {
        use crate::client::{
            Login,
            audio::Listener,
            publish::{Av1Publisher, VideoColor, VideoFormat},
        };
        use std::{path::PathBuf, process::Stdio};
        use tokio::{
            process::Command,
            time::{MissedTickBehavior, interval, timeout},
        };

        let env_path = |key| std::env::var_os(key).map(PathBuf::from).context(key);
        let sender_path = env_path("NOISE_LOOPBACK_PUBLISHER")?;
        let sender = Login::load(&sender_path)?;
        let viewer = Login::load(&env_path("NOISE_LOOPBACK_VIEWER")?)?;
        ensure!(
            sender.session != viewer.session && sender.pin == viewer.pin,
            "two independent signed-in members required"
        );
        let video = Av1Publisher::join(
            &sender,
            2,
            21,
            VideoFormat {
                width: 640,
                height: 360,
                fps: 30,
                color: VideoColor::Sdr,
            },
            false,
        )
        .await?;
        let mut listener = Listener::open(&viewer, 2, &[6]).await?;
        let chosen = player("selected")?;
        let _other = player("sibling")?;
        let child = Command::new(env_path("NOISE_LOOPBACK_CLIENT")?)
            .args(["audio", "game"])
            .arg(&sender_path)
            .args(["2", "6", "15", "21"])
            .arg(chosen.0.id().to_string())
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut end = std::pin::pin!(child.wait_with_output());
        let mut tick = interval(Duration::from_millis(10));
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let (mut received, mut matched, mut foreign) = (0, 0, 0);
        let mut video_ended_at = None;
        let output = timeout(Duration::from_secs(8), async {
            loop {
                tokio::select! {
                    output=&mut end => break output.map_err(anyhow::Error::from),
                    packet=listener.receive() => {packet?; received += 1;},
                    _=tick.tick() => {
                        let pcm=listener.mixer.render(Instant::now())?;
                        let left=power(&pcm,0,700.);
                        let right=power(&pcm,1,1300.);
                        let other_left=power(&pcm,0,1100.).max(power(&pcm,0,1300.));
                        let other_right=power(&pcm,1,1700.).max(power(&pcm,1,700.));
                        if left>4. && right>4. && left>8.*other_left && right>8.*other_right {
                            matched+=1;
                        } else if other_left>4. && other_right>4. && other_left>left && other_right>right {
                            foreign+=1;
                        }
                        if video_ended_at.is_none() && received >= 165 && matched >= 155 {
                            video.connection.close(0u8.into(), b"synthetic video ended");
                            video_ended_at = Some(Instant::now());
                        }
                    }
                }
            }
        }).await.with_context(|| format!(
            "waiting for selected-process capture: received={received}, matched={matched}, foreign={foreign}, elapsed_since_video_end={:?}",
            video_ended_at.map(|time| time.elapsed())
        ))??;
        ensure!(
            output.status.success(),
            "audio game failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let capture = String::from_utf8(output.stdout)?;
        let dropped = capture
            .lines()
            .find_map(|line| line.strip_prefix("dropped_capture_packets="))
            .context("publisher capture accounting missing")?
            .parse::<u64>()?;
        let malformed = listener.mixer.malformed_packets();
        let stop_time = video_ended_at
            .context("capture stopped before its video ended")?
            .elapsed();
        println!(
            "received_opus={received} matched_stereo_blocks={matched} foreign_or_swapped={foreign} malformed={malformed} capture_dropped={dropped} video_end_to_capture_exit_ms={}",
            stop_time.as_millis()
        );
        ensure!(
            received >= 160
                && matched >= 150
                && foreign == 0
                && malformed == 0
                && stop_time < Duration::from_secs(2),
            "selected-process audio failed stereo verification"
        );
        Ok(())
    }
}
