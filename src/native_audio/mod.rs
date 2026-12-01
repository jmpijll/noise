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
    time::Duration,
};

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

impl Capture {
    pub fn open(source: Source) -> Result<Self> {
        ensure!(
            source != Source::ProcessTree(0),
            "select a valid game process"
        );
        let (tx, rx) = mpsc::sync_channel(4);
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
        if started.recv().is_err() {
            capture.join()?;
            anyhow::bail!("loopback ended during startup");
        }
        Ok(capture)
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
    tokio::pin!(stop);
    let mut sender = tokio::select! {
        _ = &mut stop => return Ok(0),
        joined = crate::client::audio::Publisher::open_game(login, channel, track, video) => joined?,
    };
    // Dropping the calling future also stops the capture thread while its
    // external cancellation source and video session might still be alive.
    let (active, cancelled) = mpsc::channel::<()>();
    let mut worker = tokio::task::spawn_blocking(move || {
        let active = || matches!(cancelled.try_recv(), Err(mpsc::TryRecvError::Empty));
        if !active() || !sender.game_active()? {
            return Ok(0);
        }
        let mut capture = Capture::open(input)?;
        while active() && sender.game_active()? {
            if let Some(pcm) = capture.recv_timeout(Duration::from_millis(20))?
                && active()
                && let Err(error) = sender.send(pcm.first_frame, &pcm.samples)
            {
                if !sender.game_active()? {
                    break;
                }
                return Err(error);
            }
        }
        let dropped = capture.dropped_packets();
        capture.stop()?;
        Ok(dropped)
    });
    tokio::select! {
        joined = &mut worker => joined?,
        _ = &mut stop => { drop(active); worker.await? }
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
