//! A packet-path measurement. Both publishers and the viewer share one clock.
use std::{net::SocketAddr, time::Duration};

use anyhow::{Result, ensure};
use bytes::Bytes;
use noise_relay::{
    identity::RoomKey,
    relay::{MAX_PACKET, Role},
};
use quinn::{ClientConfig, Connection, Endpoint};
use tokio::{
    task::JoinSet,
    time::{Instant, sleep_until},
};

const FPS: u32 = 120;
const WARMUP_SECONDS: u32 = 5;
const HEADER: usize = 6; // track, frame (big endian), fragment index
const FRAGMENT: usize = MAX_PACKET - HEADER;

pub enum Access<'a> {
    Calibration(&'a RoomKey),
    Member {
        session: &'a str,
        channel: i64,
        transport: noise_relay::transport::NativeTransport,
    },
}

impl Access<'_> {
    async fn connect(
        &self,
        endpoint: &Endpoint,
        address: SocketAddr,
        role: Role,
    ) -> Result<Connection> {
        match self {
            Self::Calibration(key) => super::connect(endpoint, address, key, role).await,
            Self::Member {
                session, channel, ..
            } => {
                use serde_json::json;
                let role = match role {
                    Role::Publish(track) => json!({"kind":"audio","track":track}),
                    Role::PublishFrames(track) => json!({"kind":"video","track":track}),
                    Role::PublishVideo(_) => {
                        anyhow::bail!("fixed-size load requires an opaque frame track")
                    }
                    Role::WatchFrames(tracks) | Role::Watch(tracks) => {
                        json!({"kind":"watch","tracks":tracks})
                    }
                };
                let conn = endpoint
                    .connect(address, noise_relay::identity::SERVER_NAME)?
                    .await?;
                let request = json!({"session":session,"request":{"area":"media","command":{"channel":channel,"role":role}}});
                let reply =
                    noise_relay::product::request(&conn, &serde_json::to_vec(&request)?).await?;
                let result: serde_json::Value = serde_json::from_slice(&reply)?;
                ensure!(
                    result["ok"] == true,
                    "media join failed: {}",
                    result["error"]
                );
                Ok(conn)
            }
        }
    }
}

#[cfg(windows)]
struct TimerResolution;

#[cfg(windows)]
impl TimerResolution {
    fn acquire() -> Result<Self> {
        // winmm takes a millisecond count and no pointers; balance every
        // successful request when this measurement finishes.
        ensure!(
            unsafe { windows_sys::Win32::Media::timeBeginPeriod(1) } == 0,
            "cannot request 1 ms timer resolution"
        );
        Ok(Self)
    }
}

#[cfg(windows)]
impl Drop for TimerResolution {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Media::timeEndPeriod(1) };
    }
}

#[derive(Clone, Copy)]
struct Workload {
    start: Instant,
    bytes_per_frame: usize,
    frames: u32,
    frame_streams: bool,
}

impl Workload {
    fn due(self, frame: u32) -> Instant {
        self.start + Duration::from_nanos(u64::from(frame) * 1_000_000_000 / u64::from(FPS))
    }

    fn fragments(self) -> usize {
        if self.frame_streams {
            1
        } else {
            self.bytes_per_frame.div_ceil(FRAGMENT)
        }
    }

    fn fragment_size(self, index: usize) -> usize {
        if self.frame_streams {
            HEADER + self.bytes_per_frame
        } else {
            HEADER + (self.bytes_per_frame - index * FRAGMENT).min(FRAGMENT)
        }
    }
}

async fn publish(conn: Connection, track: u8, work: Workload) -> Result<()> {
    let mut packet = vec![0u8; work.fragment_size(0)];
    packet[0] = track;
    let mut sends = JoinSet::new();
    let mut wake_lag = Vec::new();
    for frame in 0..work.frames {
        sleep_until(work.due(frame)).await;
        if frame >= WARMUP_SECONDS * FPS {
            wake_lag.push(Instant::now().saturating_duration_since(work.due(frame)));
        }
        packet[1..5].copy_from_slice(&frame.to_be_bytes());
        if work.frame_streams {
            while sends.try_join_next().is_some() {}
            if sends.len() < 16 {
                let data = Bytes::copy_from_slice(&packet);
                let sender = conn.clone();
                sends.spawn(async move {
                    noise_relay::frame::send(
                        &sender,
                        data,
                        work.due(frame) + Duration::from_millis(75),
                    )
                    .await
                });
            }
            continue;
        }
        for index in 0..work.fragments() {
            packet[5] = index as u8;
            conn.send_datagram(Bytes::copy_from_slice(&packet[..work.fragment_size(index)]))?;
        }
    }
    // Keep the sender connected until the receiver's drain interval ends.
    sleep_until(work.due(work.frames) + Duration::from_millis(500)).await;
    let stats = conn.stats();
    wake_lag.sort_unstable();
    println!(
        "publisher={track} generation_lag_p95_us={}",
        wake_lag[(wake_lag.len() * 95).div_ceil(100) - 1].as_micros()
    );
    println!(
        "publisher={track} rtt_us={} cwnd_bytes={} lost_packets={} congestion_events={}",
        conn.rtt().as_micros(),
        stats.path.cwnd,
        stats.path.lost_packets,
        stats.path.congestion_events
    );
    Ok(())
}

struct TrackSample {
    seen: Vec<u128>,
    latencies: Vec<Duration>,
    payload_bytes: usize,
    fragments: usize,
    last_progress: Instant,
    newest: Option<u32>,
    max_gap: Duration,
}

impl TrackSample {
    fn new(work: Workload) -> Self {
        Self {
            seen: vec![0; work.frames as usize],
            latencies: Vec::with_capacity(work.frames as usize),
            payload_bytes: 0,
            fragments: 0,
            last_progress: work.due(WARMUP_SECONDS * FPS),
            newest: None,
            max_gap: Duration::ZERO,
        }
    }

    fn observe(&mut self, work: Workload, frame: u32, index: usize, size: usize, now: Instant) {
        let received = &mut self.seen[frame as usize];
        let fragment = 1u128 << index;
        if *received & fragment != 0 {
            return;
        }
        *received |= fragment;
        if frame < WARMUP_SECONDS * FPS {
            return;
        }
        self.payload_bytes += size - HEADER;
        self.fragments += 1;
        if received.count_ones() as usize == work.fragments() {
            self.latencies.push(now.duration_since(work.due(frame)));
            if self.newest.is_none_or(|n| frame > n) {
                let progress = now.min(work.due(work.frames));
                self.max_gap = self
                    .max_gap
                    .max(progress.saturating_duration_since(self.last_progress));
                self.last_progress = progress;
                self.newest = Some(frame);
            }
        }
    }

    fn report(&mut self, track: usize, work: Workload, mbps: u32, seconds: u32) {
        let expected = seconds * FPS;
        self.latencies.sort_unstable();
        let rank = (self.latencies.len() * 95).div_ceil(100);
        let p95 = match rank {
            0 => "unavailable".into(),
            n => self.latencies[n - 1].as_micros().to_string(),
        };
        let on_time = self
            .latencies
            .partition_point(|&v| v <= Duration::from_millis(75));
        let delivered = self.payload_bytes as f64 * 8.0 / f64::from(seconds) / 1_000_000.0;
        let gap = self
            .max_gap
            .max(
                work.due(work.frames)
                    .saturating_duration_since(self.last_progress),
            )
            .as_micros();
        println!(
            "track={track} target_mbps={mbps} received_mbps={delivered:.2} units={}/{} frames={}/{expected} within_75ms={on_time}/{expected} complete_frame_p95_us={p95} max_progress_gap_us={gap}",
            self.fragments,
            expected as usize * work.fragments(),
            self.latencies.len()
        );
    }
}

const VOICE_PPS: u32 = 50;
const VOICE_TRACK: u8 = 3;

async fn publish_voice(conn: Connection, work: Workload, markers: u32) -> Result<()> {
    let mut packet = [0u8; 160];
    packet[0] = VOICE_TRACK;
    for id in 0..markers {
        sleep_until(work.start + Duration::from_millis(u64::from(id) * 20)).await;
        packet[1..5].copy_from_slice(&id.to_be_bytes());
        conn.send_datagram(Bytes::copy_from_slice(&packet))?;
    }
    sleep_until(work.due(work.frames) + Duration::from_millis(500)).await;
    Ok(())
}

pub async fn run(
    endpoint: &Endpoint,
    config: ClientConfig,
    server: SocketAddr,
    access: Access<'_>,
    mbps: u32,
    seconds: u32,
    frame_streams: bool,
) -> Result<()> {
    #[cfg(windows)]
    let _timer = TimerResolution::acquire()?;
    let watch = if frame_streams {
        Role::WatchFrames
    } else {
        Role::Watch
    };
    let publish_role = if frame_streams {
        Role::PublishFrames
    } else {
        Role::Publish
    };
    let mode = match &access {
        Access::Member { transport, .. } => *transport,
        Access::Calibration(_) => noise_relay::transport::NativeTransport::configured()?,
    };
    // An already-written TCP keyframe holds up any track sharing its socket.
    let split = frame_streams
        && matches!(&access, Access::Member { .. })
        && mode == noise_relay::transport::NativeTransport::Tcp;
    let receivers = if split {
        Some((
            mode.client(server, config.clone())?,
            mode.client(server, config.clone())?,
        ))
    } else {
        None
    };
    let (viewer, second_viewer, voice_viewer) = if let Some((second, voice)) = &receivers {
        let (first, second, voice) = tokio::try_join!(
            access.connect(endpoint, server, watch(vec![1])),
            access.connect(second, server, watch(vec![2])),
            access.connect(voice, server, Role::Watch(vec![VOICE_TRACK])),
        )?;
        (first, Some(second), voice)
    } else {
        let shared = access
            .connect(endpoint, server, watch(vec![1, 2, VOICE_TRACK]))
            .await?;
        (shared.clone(), None, shared)
    };
    let publisher_endpoint = |port: u16| {
        if std::env::var_os("NOISE_PROBE_FIXED_PORTS").is_some() {
            let ip = if server.is_ipv4() { "0.0.0.0" } else { "::" };
            mode.client_bound(SocketAddr::new(ip.parse()?, port), config.clone())
        } else {
            mode.client(server, config.clone())
        }
    };
    let source_a = publisher_endpoint(40101)?;
    let source_b = publisher_endpoint(40102)?;
    let voice_source = mode.client(server, config)?;
    let a = access.connect(&source_a, server, publish_role(1)).await?;
    let b = access.connect(&source_b, server, publish_role(2)).await?;
    let voice = access
        .connect(&voice_source, server, Role::Publish(VOICE_TRACK))
        .await?;
    let work = Workload {
        start: Instant::now() + Duration::from_millis(100),
        bytes_per_frame: (mbps as usize * 1_000_000).div_ceil(8 * FPS as usize),
        frames: (seconds + WARMUP_SECONDS) * FPS,
        frame_streams,
    };
    ensure!(work.fragments() <= 128, "fragment tracking limit");
    let first = tokio::spawn(publish(a, 1, work));
    let second = tokio::spawn(publish(b, 2, work));
    let marker_count = (seconds + WARMUP_SECONDS) * VOICE_PPS;
    let voice_task = tokio::spawn(publish_voice(voice, work, marker_count));
    let mut voice_times = vec![None; marker_count as usize];
    let mut tracks = [TrackSample::new(work), TrackSample::new(work)];
    let end = work.due(work.frames) + Duration::from_millis(500);
    let mut reads = JoinSet::new();
    loop {
        let data = tokio::select! {
            biased;
            _ = sleep_until(end) => break,
            Some(result) = reads.join_next(), if !reads.is_empty() => {
                match result? {
                    Ok(data) => data,
                    Err(quinn::ReadToEndError::Read(quinn::ReadError::Reset(_))) => continue,
                    Err(e) => return Err(e.into()),
                }
            }
            recv = noise_relay::frame::accept(&viewer, second_viewer.as_ref()), if frame_streams && reads.len() < 32 => {
                let mut stream = recv?;
                reads.spawn(async move { stream.read_to_end(noise_relay::frame::MAX_FRAME).await.map(Bytes::from) });
                continue;
            }
            recv = voice_viewer.read_datagram() => recv?,
        };
        let now = Instant::now();
        if data.first() == Some(&VOICE_TRACK) {
            ensure!(data.len() == 160, "invalid voice marker length");
            let id = u32::from_be_bytes(data[1..5].try_into()?);
            ensure!(id < marker_count, "invalid voice marker id");
            let due = work.start + Duration::from_millis(u64::from(id) * 20);
            voice_times[id as usize].get_or_insert(now.saturating_duration_since(due));
            continue;
        }
        ensure!(
            data.len() >= HEADER && matches!(data[0], 1 | 2),
            "invalid probe packet"
        );
        let frame = u32::from_be_bytes(data[1..5].try_into()?);
        let index = usize::from(data[5]);
        ensure!(
            frame < work.frames
                && index < work.fragments()
                && data.len() == work.fragment_size(index),
            "invalid fragment"
        );
        tracks[usize::from(data[0] - 1)].observe(work, frame, index, data.len(), now);
    }
    first.await??;
    second.await??;
    voice_task.await??;
    for (i, sample) in tracks.iter_mut().enumerate() {
        sample.report(i + 1, work, mbps, seconds);
    }
    let within_deadline = |samples: &[Option<Duration>]| {
        samples
            .iter()
            .filter(|latency| latency.is_some_and(|d| d <= Duration::from_millis(75)))
            .count()
    };
    let first_second = within_deadline(&voice_times[..VOICE_PPS as usize]);
    let voice_times = &voice_times[(WARMUP_SECONDS * VOICE_PPS) as usize..];
    let on_time = within_deadline(voice_times);
    println!(
        "voice_received={}/{} voice_within_75ms={on_time}/{} rtt_us={} path_lost_packets={} first_second_within_75ms={first_second}/{VOICE_PPS} separate_voice_receiver={}",
        voice_times.iter().flatten().count(),
        voice_times.len(),
        voice_times.len(),
        voice_viewer.rtt().as_micros(),
        voice_viewer.stats().path.lost_packets,
        split
    );
    Ok(())
}
