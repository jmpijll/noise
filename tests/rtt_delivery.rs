//! Controlled-RTT local loopback integration tests for actual viewer frame
//! delivery and simultaneous voice (Section 2 of production readiness).
//!
//! Scope: synthetic VP8 and Opus over pure `127.0.0.1` UDP with a userspace
//! FIFO delay proxy covering 20, 50, 80 and 120 ms RTT. No GPU, Docker/netem
//! privileges, or external network access. This provides controlled-RTT
//! emulation evidence, not real-device or hardware-4K60 certification.
//!
//! Default CI tests run in both debug and release builds under parallel load.
//! The load-sensitive 4K-sized (500 KB keyframe / 118 KB delta @ 30 Mbps)
//! controlled-RTT test is marked `#[ignore]` for dedicated optimized runs:
//!   `cargo test --locked --release --test rtt_delivery -- --ignored --nocapture`
use std::{
    collections::{HashMap, VecDeque},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant as StdInstant},
};

use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use noise_relay::{
    accounts, control, frame, health, identity, product,
    rtc::{self, Codec, Direction, Kind, TrackMap, media},
    transport::NativeTransport,
};
use quinn::{Connection, Endpoint};
use serde_json::{Value, json};
use str0m::{
    Candidate, Event, Input, Output,
    change::SdpAnswer,
    media::{Direction as Flow, MediaKind},
    net::{Protocol as NetProtocol, Receive},
};
use tempfile::TempDir;
use tokio::{
    net::UdpSocket,
    sync::{oneshot, watch},
    task::{JoinHandle, JoinSet},
    time::{Instant, MissedTickBehavior, interval, sleep, sleep_until, timeout},
};

const WAIT: Duration = Duration::from_secs(10);
const TEST_LIMIT: Duration = Duration::from_secs(120);
const CHANNEL: i64 = accounts::GENERAL_VOICE;
const VIDEO_TRACK: u8 = 21;
const VOICE_TRACK: u8 = 22;
const RTT_MS_MATRIX: [u64; 4] = [20, 50, 80, 120];

#[path = "support/host_basics.rs"]
mod host_basics;
use host_basics::{bounded, hour_from_now, random_secret};

// ---------------------------------------------------------------------------
// Scoped 1 ms Windows multimedia timer so loopback RTT sleeps are not quantized
// to 15.625 ms ticks while the delay proxy is active.
// ---------------------------------------------------------------------------

#[cfg(windows)]
struct TimerPeriodGuard {
    active: bool,
}

#[cfg(windows)]
impl TimerPeriodGuard {
    fn acquire() -> Self {
        use windows_sys::Win32::Media::{TIMERR_NOERROR, timeBeginPeriod};
        // SAFETY: paired with `timeEndPeriod(1)` in `Drop` when `TIMERR_NOERROR`.
        let active = unsafe { timeBeginPeriod(1) } == TIMERR_NOERROR;
        Self { active }
    }
}

#[cfg(windows)]
impl Drop for TimerPeriodGuard {
    fn drop(&mut self) {
        if self.active {
            use windows_sys::Win32::Media::timeEndPeriod;
            // SAFETY: balances the successful `timeBeginPeriod(1)` call in `acquire`.
            unsafe {
                timeEndPeriod(1);
            }
        }
    }
}

#[cfg(not(windows))]
struct TimerPeriodGuard;

#[cfg(not(windows))]
impl TimerPeriodGuard {
    fn acquire() -> Self {
        Self
    }
}

// ---------------------------------------------------------------------------
// Controlled-RTT local loopback UDP proxy (FIFO, non-blocking, drop-counted)
// ---------------------------------------------------------------------------

struct BoundUdp {
    socket: UdpSocket,
    recv_buf_bytes: usize,
    send_buf_bytes: usize,
}

fn bind_large_udp() -> Result<BoundUdp> {
    let addr: SocketAddr = "127.0.0.1:0".parse()?;
    let raw = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )?;
    raw.set_nonblocking(true)?;
    let _ = raw.set_recv_buffer_size(4 * 1024 * 1024);
    let _ = raw.set_send_buffer_size(4 * 1024 * 1024);
    let recv_buf_bytes = raw.recv_buffer_size().unwrap_or(0);
    let send_buf_bytes = raw.send_buffer_size().unwrap_or(0);
    raw.bind(&addr.into())?;
    Ok(BoundUdp {
        socket: UdpSocket::from_std(raw.into())?,
        recv_buf_bytes,
        send_buf_bytes,
    })
}

/// Non-blocking UDP send so a congested socket never stalls the delay queue;
/// any send failure or `WouldBlock` is counted explicitly as a proxy drop.
fn send_nonblocking(
    sock: &UdpSocket,
    pkt: &[u8],
    dst: SocketAddr,
    sent: &AtomicU64,
    drops: &AtomicU64,
) {
    match sock.try_send_to(pkt, dst) {
        Ok(_) => {
            sent.fetch_add(1, Ordering::Relaxed);
        }
        Err(_) => {
            drops.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct UplinkCap {
    rate_kbps: u32,
    max_queue: Duration,
}

#[derive(Clone, Copy, Debug)]
struct ProxyStats {
    up_packets: u64,
    down_packets: u64,
    up_drops: u64,
    down_drops: u64,
    up_tail_drops: u64,
    max_up_queue_ms: u64,
    recv_buf_bytes: usize,
    send_buf_bytes: usize,
}

impl ProxyStats {
    fn total_drops(self) -> u64 {
        self.up_drops + self.down_drops
    }
}

struct UdpRttProxy {
    addr: SocketAddr,
    recv_buf_bytes: usize,
    send_buf_bytes: usize,
    upstream_packets: Arc<AtomicU64>,
    downstream_packets: Arc<AtomicU64>,
    upstream_drops: Arc<AtomicU64>,
    downstream_drops: Arc<AtomicU64>,
    upstream_tail_drops: Arc<AtomicU64>,
    max_upstream_queue_ms: Arc<AtomicU64>,
    _timer: TimerPeriodGuard,
    task: JoinHandle<()>,
}

impl UdpRttProxy {
    fn bind_front() -> Result<(BoundUdp, SocketAddr)> {
        let bound = bind_large_udp()?;
        let addr = bound.socket.local_addr()?;
        Ok((bound, addr))
    }

    fn start(upstream: SocketAddr, rtt: Duration) -> Result<Self> {
        let (front, _) = Self::bind_front()?;
        Self::attach_with_cap(front, upstream, rtt, None)
    }

    fn start_with_uplink_cap(upstream: SocketAddr, rtt: Duration, cap: UplinkCap) -> Result<Self> {
        let (front, _) = Self::bind_front()?;
        Self::attach_with_cap(front, upstream, rtt, Some(cap))
    }

    fn attach(front: BoundUdp, upstream: SocketAddr, rtt: Duration) -> Result<Self> {
        Self::attach_with_cap(front, upstream, rtt, None)
    }

    fn attach_with_cap(
        front: BoundUdp,
        upstream: SocketAddr,
        rtt: Duration,
        uplink_cap: Option<UplinkCap>,
    ) -> Result<Self> {
        let timer = TimerPeriodGuard::acquire();
        let addr = front.socket.local_addr()?;
        let recv_buf_bytes = front.recv_buf_bytes;
        let send_buf_bytes = front.send_buf_bytes;
        let one_way = rtt / 2;
        let front = Arc::new(front.socket);
        let upstream_packets = Arc::new(AtomicU64::new(0));
        let downstream_packets = Arc::new(AtomicU64::new(0));
        let upstream_drops = Arc::new(AtomicU64::new(0));
        let downstream_drops = Arc::new(AtomicU64::new(0));
        let upstream_tail_drops = Arc::new(AtomicU64::new(0));
        let max_upstream_queue_ms = Arc::new(AtomicU64::new(0));
        let up_count = upstream_packets.clone();
        let down_count = downstream_packets.clone();
        let up_drops = upstream_drops.clone();
        let down_drops = downstream_drops.clone();
        let up_tail_drops = upstream_tail_drops.clone();
        let max_up_q = max_upstream_queue_ms.clone();

        let task = tokio::spawn(async move {
            let mut routes: HashMap<SocketAddr, Arc<UdpSocket>> = HashMap::new();
            let mut downstream_tasks = JoinSet::new();
            let mut queue: VecDeque<(Instant, Arc<UdpSocket>, Bytes)> = VecDeque::new();
            let mut last_up_due = Instant::now();
            let mut buf = vec![0u8; 65_535];

            loop {
                let now = Instant::now();
                while queue.front().is_some_and(|(due, _, _)| *due <= now) {
                    let (_, back, pkt) = queue.pop_front().unwrap();
                    send_nonblocking(&back, &pkt, upstream, &up_count, &up_drops);
                }

                let next_due = queue.front().map(|(due, _, _)| *due);
                tokio::select! {
                    biased;
                    _ = async {
                        sleep_until(next_due.unwrap()).await;
                    }, if next_due.is_some() => {}
                    res = front.recv_from(&mut buf) => {
                        let Ok((n, client_addr)) = res else { continue };
                        let arrived = Instant::now();
                        Self::enqueue_upstream(
                            &mut routes,
                            &mut downstream_tasks,
                            &front,
                            upstream,
                            one_way,
                            uplink_cap,
                            &mut last_up_due,
                            &up_tail_drops,
                            &max_up_q,
                            &down_count,
                            &down_drops,
                            &mut queue,
                            client_addr,
                            arrived,
                            Bytes::copy_from_slice(&buf[..n]),
                        );
                        for _ in 0..63 {
                            match front.try_recv_from(&mut buf) {
                                Ok((n, client_addr)) => {
                                    Self::enqueue_upstream(
                                        &mut routes,
                                        &mut downstream_tasks,
                                        &front,
                                        upstream,
                                        one_way,
                                        uplink_cap,
                                        &mut last_up_due,
                                        &up_tail_drops,
                                        &max_up_q,
                                        &down_count,
                                        &down_drops,
                                        &mut queue,
                                        client_addr,
                                        arrived,
                                        Bytes::copy_from_slice(&buf[..n]),
                                    );
                                }
                                Err(_) => break,
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            addr,
            recv_buf_bytes,
            send_buf_bytes,
            upstream_packets,
            downstream_packets,
            upstream_drops,
            downstream_drops,
            upstream_tail_drops,
            max_upstream_queue_ms,
            _timer: timer,
            task,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_upstream(
        routes: &mut HashMap<SocketAddr, Arc<UdpSocket>>,
        downstream_tasks: &mut JoinSet<()>,
        front: &Arc<UdpSocket>,
        upstream: SocketAddr,
        one_way: Duration,
        uplink_cap: Option<UplinkCap>,
        last_up_due: &mut Instant,
        up_tail_drops: &Arc<AtomicU64>,
        max_up_queue_ms: &Arc<AtomicU64>,
        down_count: &Arc<AtomicU64>,
        down_drops: &Arc<AtomicU64>,
        queue: &mut VecDeque<(Instant, Arc<UdpSocket>, Bytes)>,
        client_addr: SocketAddr,
        arrived: Instant,
        pkt: Bytes,
    ) {
        let back = if let Some(existing) = routes.get(&client_addr) {
            existing.clone()
        } else {
            let Ok(bound) = bind_large_udp() else { return };
            let back = Arc::new(bound.socket);
            routes.insert(client_addr, back.clone());
            let back_rx = back.clone();
            let front_tx = front.clone();
            let down_count = down_count.clone();
            let down_drops = down_drops.clone();
            downstream_tasks.spawn(async move {
                let mut down_queue: VecDeque<(Instant, Bytes)> = VecDeque::new();
                let mut buf = vec![0u8; 65_535];
                loop {
                    let now = Instant::now();
                    while down_queue.front().is_some_and(|(due, _)| *due <= now) {
                        let (_, pkt) = down_queue.pop_front().unwrap();
                        send_nonblocking(&front_tx, &pkt, client_addr, &down_count, &down_drops);
                    }
                    let next_due = down_queue.front().map(|(due, _)| *due);
                    tokio::select! {
                        biased;
                        _ = async {
                            sleep_until(next_due.unwrap()).await;
                        }, if next_due.is_some() => {}
                        res = back_rx.recv_from(&mut buf) => {
                            let Ok((n, src)) = res else { continue };
                            let arrived = Instant::now();
                            if src == upstream {
                                down_queue.push_back((
                                    arrived + one_way,
                                    Bytes::copy_from_slice(&buf[..n]),
                                ));
                            }
                            for _ in 0..63 {
                                match back_rx.try_recv_from(&mut buf) {
                                    Ok((n, src)) => {
                                        if src == upstream {
                                            down_queue.push_back((
                                                arrived + one_way,
                                                Bytes::copy_from_slice(&buf[..n]),
                                            ));
                                        }
                                    }
                                    Err(_) => break,
                                }
                            }
                        }
                    }
                }
            });
            back
        };
        let arrival = arrived + one_way;
        let due = if let Some(cap) = uplink_cap {
            let serialize = Duration::from_nanos(
                (pkt.len() as u64).saturating_mul(8_000_000) / u64::from(cap.rate_kbps.max(1)),
            );
            let candidate = (*last_up_due).max(arrival) + serialize;
            let queue_wait = candidate.saturating_duration_since(arrival);
            if queue_wait > cap.max_queue {
                up_tail_drops.fetch_add(1, Ordering::Relaxed);
                return;
            }
            max_up_queue_ms.fetch_max(queue_wait.as_millis() as u64, Ordering::Relaxed);
            *last_up_due = candidate;
            candidate
        } else {
            arrival
        };
        queue.push_back((due, back, pkt));
    }

    fn addr(&self) -> SocketAddr {
        self.addr
    }

    fn stats(&self) -> ProxyStats {
        ProxyStats {
            up_packets: self.upstream_packets.load(Ordering::Relaxed),
            down_packets: self.downstream_packets.load(Ordering::Relaxed),
            up_drops: self.upstream_drops.load(Ordering::Relaxed),
            down_drops: self.downstream_drops.load(Ordering::Relaxed),
            up_tail_drops: self.upstream_tail_drops.load(Ordering::Relaxed),
            max_up_queue_ms: self.max_upstream_queue_ms.load(Ordering::Relaxed),
            recv_buf_bytes: self.recv_buf_bytes,
            send_buf_bytes: self.send_buf_bytes,
        }
    }
}

impl Drop for UdpRttProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

// ---------------------------------------------------------------------------
// Host fixture (explicit NativeTransport::Udp so loopback UDP proxies always match)
// ---------------------------------------------------------------------------

struct Host {
    _temp: TempDir,
    dir: PathBuf,
    addr: SocketAddr,
    endpoint: Endpoint,
    task: JoinHandle<Result<()>>,
    owner_endpoint: Endpoint,
    owner: Connection,
    owner_session: String,
}

#[derive(Clone, Copy, Debug, Default)]
struct RelayDropCounts {
    relay_read_drops: u64,
    relay_full_drops: u64,
    relay_delivery_drops: u64,
    relay_unconfirmed_deliveries: u64,
}

async fn connect_udp(dir: &Path, addr: SocketAddr) -> Result<(Endpoint, Connection)> {
    let pin = identity::fingerprint(&dir.join("client"))?;
    let config = identity::pinned_client_config_for(pin, NativeTransport::Udp)?;
    let endpoint = NativeTransport::Udp.client_bound("127.0.0.1:0".parse()?, config)?;
    let conn = timeout(WAIT, endpoint.connect(addr, identity::SERVER_NAME)?).await??;
    Ok((endpoint, conn))
}

async fn call(
    conn: &Connection,
    session: Option<&str>,
    area: &str,
    command: Value,
) -> Result<Value> {
    let envelope = json!({"session": session, "request": {"area": area, "command": command}});
    let bytes = product::request(conn, &serde_json::to_vec(&envelope)?).await?;
    let value: Value = serde_json::from_slice(&bytes)?;
    ensure!(value["ok"] == true, "request failed: {value}");
    Ok(value["result"].clone())
}

impl Host {
    async fn start() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("state");
        identity::initialize(&dir)?;
        let mut db = product::open_store(&dir, true)?;
        let invite = accounts::bootstrap(&mut db)?["invite"]
            .as_str()
            .context("invite")?
            .to_owned();
        drop(db);
        let server_config = identity::server_config_for(&dir, NativeTransport::Udp)?;
        let endpoint = NativeTransport::Udp.server("127.0.0.1:0".parse()?, server_config)?;
        let addr = endpoint.local_addr()?;
        let (serving, owned) = (endpoint.clone(), dir.clone());
        let task = tokio::spawn(async move { product::serve(serving, &owned, None).await });
        let (owner_endpoint, owner) = connect_udp(&dir, addr).await?;
        let owner_session = random_secret();
        call(
            &owner,
            None,
            "account",
            json!({"op":"join","invite":invite,"join_secret":owner_session,"display_name":"Host"}),
        )
        .await?;
        Ok(Self {
            _temp: temp,
            dir,
            addr,
            endpoint,
            task,
            owner_endpoint,
            owner,
            owner_session,
        })
    }

    async fn member(&self, name: &str) -> Result<String> {
        let invite = call(
            &self.owner,
            Some(&self.owner_session),
            "account",
            json!({"op":"create_invite","expires_at":hour_from_now(),"max_uses":1}),
        )
        .await?["invite"]
            .as_str()
            .context("invite")?
            .to_owned();
        let session = random_secret();
        call(
            &self.owner,
            None,
            "account",
            json!({"op":"join","invite":invite,"join_secret":session,"display_name":name}),
        )
        .await?;
        Ok(session)
    }

    async fn native_via(
        &self,
        addr: SocketAddr,
        session: &str,
        role: Value,
    ) -> Result<(Endpoint, Connection)> {
        let (endpoint, conn) = connect_udp(&self.dir, addr).await?;
        call(
            &conn,
            Some(session),
            "media",
            json!({"channel": CHANNEL, "role": role}),
        )
        .await?;
        Ok((endpoint, conn))
    }

    async fn gateway(&self, configure: impl FnOnce(&mut rtc::RtcConfig)) -> Result<rtc::Gateway> {
        let any: SocketAddr = "127.0.0.1:0".parse()?;
        let mut config = rtc::RtcConfig::new(any, any);
        configure(&mut config);
        let pin = identity::fingerprint(&self.dir.join("client"))?;
        let client_cfg = identity::pinned_client_config_for(pin, NativeTransport::Udp)?;
        let upstream = rtc::Upstream {
            endpoint: NativeTransport::Udp.client_bound("127.0.0.1:0".parse()?, client_cfg)?,
            addr: self.addr,
            server_name: identity::SERVER_NAME.to_owned(),
        };
        rtc::Gateway::bind(config, upstream).await
    }

    async fn relay_drops(&self) -> Result<RelayDropCounts> {
        let overview = call(
            &self.owner,
            Some(&self.owner_session),
            "health",
            json!({"op": "overview"}),
        )
        .await?;
        let metrics = &overview["video"]["metrics"];
        Ok(RelayDropCounts {
            relay_read_drops: metrics["relay_read_drops"]
                .as_u64()
                .context("missing video.metrics.relay_read_drops")?,
            relay_full_drops: metrics["relay_full_drops"]
                .as_u64()
                .context("missing video.metrics.relay_full_drops")?,
            relay_delivery_drops: metrics["relay_delivery_drops"]
                .as_u64()
                .context("missing video.metrics.relay_delivery_drops")?,
            relay_unconfirmed_deliveries: metrics["relay_unconfirmed_deliveries"]
                .as_u64()
                .context("missing video.metrics.relay_unconfirmed_deliveries")?,
        })
    }

    async fn shutdown(self) {
        self.owner.close(0u8.into(), b"done");
        self.owner_endpoint.close(0u8.into(), b"done");
        self.endpoint.close(0u8.into(), b"done");
        let abort = self.task.abort_handle();
        if timeout(Duration::from_secs(2), self.task).await.is_err() {
            abort.abort();
        }
    }
}

// ---------------------------------------------------------------------------
// Synthetic VP8 and Opus payloads & shared accounting helpers
// ---------------------------------------------------------------------------

fn make_vp8(frame_idx: u16, key: bool, size: usize) -> Vec<u8> {
    let mut f = if key {
        vec![0x50, 0x2a, 0x00, 0x9d, 0x01, 0x2a, 0x00, 0x0f, 0x70, 0x08]
    } else {
        vec![0x51, 0x2a, 0x00]
    };
    f.extend_from_slice(&frame_idx.to_be_bytes());
    f.resize(size, (frame_idx as u8) ^ 0x5a);
    f
}

fn vp8_frame_idx(data: &[u8]) -> Option<u16> {
    let offset = if media::vp8_is_keyframe(data) { 10 } else { 3 };
    let bytes: [u8; 2] = data.get(offset..offset + 2)?.try_into().ok()?;
    Some(u16::from_be_bytes(bytes))
}

fn verify_vp8_payload(data: &[u8], expected_idx: u16) -> bool {
    let fill = (expected_idx as u8) ^ 0x5a;
    data.len() >= 16 && data.last().copied() == Some(fill)
}

fn make_opus(tag: u8, seq: u16) -> Vec<u8> {
    let mut packet = vec![0xfc, tag];
    packet.extend_from_slice(&seq.to_be_bytes());
    packet.extend(std::iter::repeat_n(tag, 60));
    packet
}

fn str0m_config() -> str0m::RtcConfig {
    str0m::RtcConfig::new().set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
}

fn record_send_result(
    res: std::result::Result<Result<()>, tokio::task::JoinError>,
    ok: &mut u64,
    err: &mut u64,
    first_err: &mut Option<String>,
) {
    match res {
        Ok(Ok(())) => *ok += 1,
        Ok(Err(e)) => {
            *err += 1;
            if first_err.is_none() {
                *first_err = Some(format!("{e:#}"));
            }
        }
        Err(e) => {
            *err += 1;
            if first_err.is_none() {
                *first_err = Some(format!("join error: {e}"));
            }
        }
    }
}

fn summarize_delays(delays: &mut [Duration]) -> (Duration, Duration, Duration) {
    if delays.is_empty() {
        return (Duration::ZERO, Duration::ZERO, Duration::ZERO);
    }
    delays.sort_unstable();
    let min = delays[0];
    let max = *delays.last().unwrap();
    let p95_idx = ((delays.len() - 1) * 95) / 100;
    (min, delays[p95_idx], max)
}

fn spawn_voice_feeder(
    voice_pub: Connection,
    stop: Arc<AtomicBool>,
) -> (Arc<AtomicU64>, JoinHandle<()>) {
    let sent = Arc::new(AtomicU64::new(0));
    let sent_counter = sent.clone();
    let handle = tokio::spawn(async move {
        let mut pace = interval(Duration::from_millis(20));
        pace.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut seq = 0u16;
        while !stop.load(Ordering::Relaxed) {
            pace.tick().await;
            let payload = make_opus(0xc4, seq);
            if let Ok(unit) = media::encode_audio(VOICE_TRACK, u32::from(seq) * 960, &payload)
                && voice_pub.send_datagram(unit).is_ok()
            {
                sent_counter.fetch_add(1, Ordering::Relaxed);
            }
            seq = seq.wrapping_add(1);
        }
    });
    (sent, handle)
}

// ---------------------------------------------------------------------------
// Native viewer runner (reused by CI default and release 4K-bitrate test)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct NativeProfile {
    label: &'static str,
    total_frames: u16,
    frame_interval_ms: u64,
    delta_bytes: usize,
    periodic_kf_bytes: usize,
    periodic_kf_stride: u16,
    min_kfs: u64,
    min_deltas: u64,
    max_sender_err: u64,
    max_relay_drops: u64,
    max_unconfirmed_deliveries: u64,
    max_stream_errs: u64,
    max_post_startup_kf_reqs: u64,
}

struct NativeViewerReport {
    rx_kfs: u64,
    rx_deltas: u64,
    stream_errors: u64,
    corrupted: u64,
    voice_rx: u64,
    max_voice_gap: Duration,
    e2e_delays: Vec<Duration>,
}

fn native_frame_plan(profile: NativeProfile, frame_idx: u16, extra_kf: bool) -> (bool, usize) {
    const RAMP: [usize; 10] = [
        6_000, 6_000, 8_000, 10_000, 14_000, 18_000, 24_000, 30_000, 36_000, 42_000,
    ];
    let periodic_kf = frame_idx == 0 || frame_idx % profile.periodic_kf_stride == 0;
    let is_kf = periodic_kf || extra_kf;
    let size = if (frame_idx as usize) < RAMP.len() {
        RAMP[frame_idx as usize].min(profile.delta_bytes)
    } else if is_kf {
        profile.periodic_kf_bytes
    } else {
        profile.delta_bytes
    };
    (is_kf, size)
}

async fn run_native_rtt_case(viewer_rtt: Duration, profile: NativeProfile) -> Result<()> {
    let pub_rtt = (viewer_rtt / 2).max(Duration::from_millis(10));
    let host = Host::start().await?;
    let alice = host.member("Alice").await?;
    let bob = host.member("Bob").await?;

    let pub_proxy = UdpRttProxy::start(host.addr, pub_rtt)?;
    let viewer_proxy = UdpRttProxy::start(host.addr, viewer_rtt)?;

    let (pub_ep, native_pub) = host
        .native_via(
            pub_proxy.addr(),
            &alice,
            json!({"kind":"video","track":VIDEO_TRACK,"codec":"vp8"}),
        )
        .await?;
    let (voice_ep, voice_pub) = host
        .native_via(
            pub_proxy.addr(),
            &alice,
            json!({"kind":"audio","track":VOICE_TRACK,"codec":"opus"}),
        )
        .await?;
    let _ = control::video_target(&native_pub, 30_000).await?;

    let (viewer_ep, native_viewer) = host
        .native_via(
            viewer_proxy.addr(),
            &bob,
            json!({"kind":"watch","tracks":[VIDEO_TRACK, VOICE_TRACK]}),
        )
        .await?;

    // Consume the initial automatic watch-join keyframe signal so startup is
    // aligned; any further retries before the first keyframe reaches the viewer
    // are tracked separately from post-startup keyframe requests.
    timeout(WAIT, control::next_keyframe(&native_pub)).await??;

    let measured_pub_rtt = native_pub.rtt();
    let measured_viewer_rtt = native_viewer.rtt();
    ensure!(
        measured_viewer_rtt >= viewer_rtt * 3 / 4,
        "viewer QUIC RTT did not reflect controlled proxy: target={viewer_rtt:?} measured={measured_viewer_rtt:?}"
    );
    ensure!(
        measured_pub_rtt >= pub_rtt * 3 / 4,
        "publisher QUIC RTT did not reflect controlled proxy: target={pub_rtt:?} measured={measured_pub_rtt:?}"
    );

    let first_kf_delivered = Arc::new(AtomicBool::new(false));
    let total_kf_reqs = Arc::new(AtomicU64::new(0));
    let post_startup_kf_reqs = Arc::new(AtomicU64::new(0));
    let send_kf_flag = Arc::new(AtomicBool::new(false));
    let kf_task = {
        let conn = native_pub.clone();
        let total_reqs = total_kf_reqs.clone();
        let post_reqs = post_startup_kf_reqs.clone();
        let delivered = first_kf_delivered.clone();
        let flag = send_kf_flag.clone();
        tokio::spawn(async move {
            while control::next_keyframe(&conn).await.is_ok() {
                total_reqs.fetch_add(1, Ordering::Relaxed);
                if delivered.load(Ordering::Acquire) {
                    post_reqs.fetch_add(1, Ordering::Relaxed);
                }
                flag.store(true, Ordering::Relaxed);
            }
        })
    };

    let sent_times: Arc<Mutex<HashMap<u16, StdInstant>>> = Arc::new(Mutex::new(HashMap::new()));
    let rx_video_total = Arc::new(AtomicUsize::new(0));
    let (viewer_stop_tx, mut viewer_stop_rx) = oneshot::channel::<()>();
    let viewer_task = {
        let conn = native_viewer.clone();
        let sent_times = sent_times.clone();
        let rx_video_total = rx_video_total.clone();
        let first_kf_delivered = first_kf_delivered.clone();
        tokio::spawn(async move {
            let mut reads = JoinSet::new();
            let mut rx_kfs = 0u64;
            let mut rx_deltas = 0u64;
            let mut stream_errors = 0u64;
            let mut corrupted = 0u64;
            let mut voice_rx = 0u64;
            let mut last_voice_at: Option<StdInstant> = None;
            let mut max_voice_gap = Duration::ZERO;
            let mut e2e_delays = Vec::new();

            loop {
                tokio::select! {
                    res = conn.accept_uni() => {
                        match res {
                            Ok(mut stream) => {
                                reads.spawn(async move {
                                    let res = stream.read_to_end(frame::MAX_FRAME).await;
                                    (res, StdInstant::now())
                                });
                            }
                            Err(_) => break,
                        }
                    }
                    Some(joined) = reads.join_next(), if !reads.is_empty() => {
                        match joined {
                            Ok((Ok(raw), received_at)) => {
                                match media::decode(Bytes::from(raw)) {
                                    Ok(unit) if unit.track == VIDEO_TRACK && unit.kind == Kind::Video => {
                                        if let Some(idx) = vp8_frame_idx(&unit.payload)
                                            && verify_vp8_payload(&unit.payload, idx)
                                        {
                                            if unit.keyframe {
                                                rx_kfs += 1;
                                                first_kf_delivered.store(true, Ordering::Release);
                                            } else {
                                                rx_deltas += 1;
                                            }
                                            if let Some(sent_at) = sent_times.lock().unwrap().get(&idx).copied() {
                                                e2e_delays.push(received_at.saturating_duration_since(sent_at));
                                            }
                                            rx_video_total.fetch_add(1, Ordering::Relaxed);
                                        } else {
                                            corrupted += 1;
                                        }
                                    }
                                    _ => corrupted += 1,
                                }
                            }
                            Ok((Err(_), _)) | Err(_) => {
                                stream_errors += 1;
                            }
                        }
                    }
                    res = conn.read_datagram() => {
                        match res {
                            Ok(raw) => {
                                if let Ok(unit) = media::decode(raw)
                                    && unit.track == VOICE_TRACK
                                    && unit.kind == Kind::Audio
                                    && unit.payload.len() == 64
                                    && unit.payload[0] == 0xfc
                                    && unit.payload[1] == 0xc4
                                {
                                    let now = StdInstant::now();
                                    if let Some(prev) = last_voice_at {
                                        max_voice_gap = max_voice_gap.max(now.saturating_duration_since(prev));
                                    }
                                    last_voice_at = Some(now);
                                    voice_rx += 1;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    _ = &mut viewer_stop_rx => break,
                }
            }

            NativeViewerReport {
                rx_kfs,
                rx_deltas,
                stream_errors,
                corrupted,
                voice_rx,
                max_voice_gap,
                e2e_delays,
            }
        })
    };

    let voice_stop = Arc::new(AtomicBool::new(false));
    let (voice_sent, voice_task) = spawn_voice_feeder(voice_pub.clone(), voice_stop.clone());

    let send_budget = if cfg!(debug_assertions) {
        Duration::from_millis(1000)
    } else {
        Duration::from_millis(350)
    };
    let mut pace = interval(Duration::from_millis(profile.frame_interval_ms));
    pace.set_missed_tick_behavior(MissedTickBehavior::Delay);

    let mut sends = JoinSet::new();
    let mut sender_ok = 0u64;
    let mut sender_err = 0u64;
    let mut first_send_err: Option<String> = None;
    let mut seq = 0u8;

    for frame_idx in 0..profile.total_frames {
        pace.tick().await;
        while let Some(res) = sends.try_join_next() {
            record_send_result(res, &mut sender_ok, &mut sender_err, &mut first_send_err);
        }
        if sends.len() >= 16
            && let Some(res) = sends.join_next().await
        {
            record_send_result(res, &mut sender_ok, &mut sender_err, &mut first_send_err);
        }
        let extra_kf = send_kf_flag.swap(false, Ordering::Relaxed);
        let (is_kf, size) = native_frame_plan(profile, frame_idx, extra_kf);
        let payload = make_vp8(frame_idx, is_kf, size);
        let unit = media::encode_video_codec(
            Codec::Vp8,
            VIDEO_TRACK,
            seq,
            u32::from(frame_idx) * 4500,
            is_kf,
            &payload,
        )?;
        seq = seq.wrapping_add(1);
        sent_times
            .lock()
            .unwrap()
            .insert(frame_idx, StdInstant::now());
        let conn = native_pub.clone();
        let deadline = Instant::now() + send_budget;
        sends.spawn(async move { frame::send_video(&conn, unit, deadline).await });
    }

    while let Some(res) = sends.join_next().await {
        record_send_result(res, &mut sender_ok, &mut sender_err, &mut first_send_err);
    }

    let drain_deadline = Instant::now() + Duration::from_millis(2000);
    while Instant::now() < drain_deadline
        && rx_video_total.load(Ordering::Relaxed) < usize::from(profile.total_frames)
    {
        sleep(Duration::from_millis(20)).await;
    }

    voice_stop.store(true, Ordering::Relaxed);
    let _ = timeout(WAIT, voice_task).await;
    sleep(viewer_rtt + Duration::from_millis(50)).await;
    let _ = viewer_stop_tx.send(());
    let mut report = timeout(WAIT, viewer_task).await??;
    let relay_drops = host.relay_drops().await?;
    let total_reqs = total_kf_reqs.load(Ordering::Relaxed);
    let post_reqs = post_startup_kf_reqs.load(Ordering::Relaxed);
    let voice_sent_total = voice_sent.load(Ordering::Relaxed);
    let (min_e2e, p95_e2e, max_e2e) = summarize_delays(&mut report.e2e_delays);
    let pub_stats = pub_proxy.stats();
    let vw_stats = viewer_proxy.stats();

    let diag = format!(
        "native[{label}] rtt={viewer_rtt:?} pub_rtt={measured_pub_rtt:?} viewer_rtt={measured_viewer_rtt:?} \
         sender=(ok={sender_ok},err={sender_err},first_err={first_send_err:?}) \
         relay=(read_drops={},full_drops={},delivery_drops={},unconfirmed={}) \
         kf_reqs=(total={total_reqs},post_startup={post_reqs}) \
         viewer=(kfs={},deltas={},stream_errs={},corrupted={}) \
         voice=(sent={voice_sent_total},rx={},max_gap={:?}) \
         e2e=(min={min_e2e:?},p95={p95_e2e:?},max={max_e2e:?}) \
         proxy=(pub_pkts={}/{},pub_drops={}/{},pub_buf={}/{},vw_pkts={}/{},vw_drops={}/{},vw_buf={}/{})",
        relay_drops.relay_read_drops,
        relay_drops.relay_full_drops,
        relay_drops.relay_delivery_drops,
        relay_drops.relay_unconfirmed_deliveries,
        report.rx_kfs,
        report.rx_deltas,
        report.stream_errors,
        report.corrupted,
        report.voice_rx,
        report.max_voice_gap,
        pub_stats.up_packets,
        pub_stats.down_packets,
        pub_stats.up_drops,
        pub_stats.down_drops,
        pub_stats.recv_buf_bytes,
        pub_stats.send_buf_bytes,
        vw_stats.up_packets,
        vw_stats.down_packets,
        vw_stats.up_drops,
        vw_stats.down_drops,
        vw_stats.recv_buf_bytes,
        vw_stats.send_buf_bytes,
        label = profile.label,
    );
    eprintln!("{diag}");

    kf_task.abort();
    native_pub.close(0u8.into(), b"done");
    voice_pub.close(0u8.into(), b"done");
    native_viewer.close(0u8.into(), b"done");
    pub_ep.close(0u8.into(), b"done");
    voice_ep.close(0u8.into(), b"done");
    viewer_ep.close(0u8.into(), b"done");
    drop(pub_proxy);
    drop(viewer_proxy);
    host.shutdown().await;

    let min_expected_one_way =
        ((pub_rtt + viewer_rtt) / 2).saturating_sub(Duration::from_millis(12));
    ensure!(
        pub_stats.up_packets > 50
            && pub_stats.down_packets > 20
            && vw_stats.up_packets > 20
            && vw_stats.down_packets > 50,
        "controlled-RTT proxy did not carry full bidirectional media traffic: {diag}"
    );
    ensure!(
        pub_stats.total_drops() == 0 && vw_stats.total_drops() == 0,
        "controlled-RTT proxy dropped UDP packets: {diag}"
    );
    ensure!(
        min_e2e >= min_expected_one_way,
        "measured video e2e delay below controlled one-way floor ({min_expected_one_way:?}): {diag}"
    );
    ensure!(
        sender_err <= profile.max_sender_err,
        "publisher frame::send_video failures exceeded bound ({}): {diag}",
        profile.max_sender_err
    );
    ensure!(
        report.corrupted == 0,
        "native viewer received corrupted payload: {diag}"
    );
    ensure!(
        report.stream_errors <= profile.max_stream_errs,
        "native viewer stream resets exceeded bound ({}): {diag}",
        profile.max_stream_errs
    );
    ensure!(
        relay_drops.relay_full_drops == 0,
        "relay backpressure queue overflowed under controlled RTT: {diag}"
    );
    let total_relay_drops = relay_drops.relay_read_drops + relay_drops.relay_delivery_drops;
    ensure!(
        total_relay_drops <= profile.max_relay_drops,
        "relay read/delivery drops exceeded bound ({}): {diag}",
        profile.max_relay_drops
    );
    ensure!(
        relay_drops.relay_unconfirmed_deliveries <= profile.max_unconfirmed_deliveries,
        "relay unconfirmed ACK deliveries exceeded bound ({}): {diag}",
        profile.max_unconfirmed_deliveries
    );
    ensure!(
        report.rx_kfs >= profile.min_kfs,
        "expected initial + periodic large keyframes delivered intact (need >={}): {diag}",
        profile.min_kfs
    );
    ensure!(
        report.rx_deltas >= profile.min_deltas,
        "expected delta continuity under controlled RTT (need >={}): {diag}",
        profile.min_deltas
    );
    ensure!(
        total_reqs <= 3 && post_reqs <= profile.max_post_startup_kf_reqs,
        "unexpected keyframe requests on clean controlled-RTT link: {diag}"
    );
    ensure!(
        report.voice_rx >= 60 && report.voice_rx * 100 >= voice_sent_total * 85,
        "simultaneous voice packet delivery fell below threshold: {diag}"
    );
    ensure!(
        report.max_voice_gap < Duration::from_millis(500),
        "voice gap stalled during periodic large keyframes: {diag}"
    );
    let max_p95 = if cfg!(debug_assertions) {
        pub_rtt + viewer_rtt + Duration::from_millis(600)
    } else {
        pub_rtt + viewer_rtt + Duration::from_millis(250)
    };
    ensure!(
        p95_e2e <= max_p95,
        "p95 video end-to-end delay exceeded bound ({max_p95:?}): {diag}"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Browser viewer runner (reused by CI default and release 4K-bitrate test)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct BrowserProfile {
    label: &'static str,
    pub_rtt_ms: u64,
    total_frames: u16,
    frame_interval_ms: u64,
    send_budget_ms: u64,
    drain_ms: u64,
    delta_bytes: usize,
    periodic_kf_bytes: usize,
    periodic_kf_stride: u16,
    min_kfs: u64,
    min_deltas: u64,
    max_sender_err: u64,
    max_relay_drops: u64,
    max_unconfirmed_deliveries: u64,
}

struct BrowserViewerReport {
    rx_kfs: u64,
    rx_deltas: u64,
    corrupted: u64,
    first_video_is_kf: Option<bool>,
    voice_rx: u64,
    max_voice_gap: Duration,
    e2e_delays: Vec<Duration>,
}

fn browser_frame_plan(
    profile: BrowserProfile,
    frame_idx: u16,
    requested_kf: bool,
) -> (bool, usize) {
    const RAMP: [usize; 8] = [
        12_000, 12_000, 16_000, 22_000, 30_000, 40_000, 52_000, 64_000,
    ];
    let periodic_kf = frame_idx == 0 || frame_idx % profile.periodic_kf_stride == 0;
    let is_kf = periodic_kf || requested_kf;
    let size = if (frame_idx as usize) < RAMP.len() {
        RAMP[frame_idx as usize].min(profile.delta_bytes)
    } else if is_kf {
        profile.periodic_kf_bytes
    } else {
        profile.delta_bytes
    };
    (is_kf, size)
}

async fn run_browser_rtt_case(viewer_rtt: Duration, profile: BrowserProfile) -> Result<()> {
    let pub_rtt = Duration::from_millis(profile.pub_rtt_ms);
    let target_kbps = 30_000u32;
    let host = Host::start().await?;
    let alice = host.member("Alice").await?;
    let bob = host.member("Bob").await?;

    let pub_proxy = UdpRttProxy::start(host.addr, pub_rtt)?;
    let (browser_front, browser_proxy_addr) = UdpRttProxy::bind_front()?;
    let gw_metrics: &'static health::StreamMetrics = Box::leak(Box::default());
    let gateway = host
        .gateway(|cfg| {
            cfg.public = browser_proxy_addr;
            cfg.metrics = Some(gw_metrics);
        })
        .await?;
    let browser_proxy = UdpRttProxy::attach(browser_front, gateway.local_addr(), viewer_rtt)?;

    let (pub_ep, native_pub) = host
        .native_via(
            pub_proxy.addr(),
            &alice,
            json!({"kind":"video","track":VIDEO_TRACK,"codec":"vp8"}),
        )
        .await?;
    let (voice_ep, voice_pub) = host
        .native_via(
            pub_proxy.addr(),
            &alice,
            json!({"kind":"audio","track":VOICE_TRACK,"codec":"opus"}),
        )
        .await?;
    let _ = control::video_target(&native_pub, target_kbps).await?;

    let mut peer = str0m_config()
        .set_reordering_size_video(1024)
        .set_send_buffer_video(2048)
        .build(StdInstant::now());
    let bound_browser = bind_large_udp()?;
    let socket = bound_browser.socket;
    let local = socket.local_addr()?;
    peer.add_local_candidate(Candidate::host(local, "udp")?);
    let mut api = peer.sdp_api();
    let video_mid = api.add_media(MediaKind::Video, Flow::RecvOnly, None, None, None);
    let audio_mid = api.add_media(MediaKind::Audio, Flow::RecvOnly, None, None, None);
    let (offer, pending) = api.apply().context("offer")?;
    let answer = gateway
        .answer(rtc::Offer {
            session: bob,
            member_id: None,
            video_target_kbps: None,
            watch_video_kbps: Some(target_kbps),
            channel: CHANNEL,
            sdp: offer.to_sdp_string(),
            tracks: vec![
                TrackMap {
                    mid: video_mid.to_string(),
                    track: VIDEO_TRACK,
                    generation: None,
                    direction: Direction::Watch,
                    kind: Kind::Video,
                    codec: Some(Codec::Vp8),
                    audio_source: None,
                },
                TrackMap {
                    mid: audio_mid.to_string(),
                    track: VOICE_TRACK,
                    generation: None,
                    direction: Direction::Watch,
                    kind: Kind::Audio,
                    codec: Some(Codec::Opus),
                    audio_source: None,
                },
            ],
        })
        .await?;
    peer.sdp_api()
        .accept_answer(pending, SdpAnswer::from_sdp_string(&answer.sdp)?)?;

    let (connected_tx, mut connected) = watch::channel(false);
    let first_kf_delivered = Arc::new(AtomicBool::new(false));
    let sent_times: Arc<Mutex<HashMap<u16, StdInstant>>> = Arc::new(Mutex::new(HashMap::new()));
    let rx_video_total = Arc::new(AtomicUsize::new(0));
    let (viewer_stop_tx, mut viewer_stop_rx) = oneshot::channel::<()>();

    let viewer_task = {
        let sent_times = sent_times.clone();
        let rx_video_total = rx_video_total.clone();
        let first_kf_delivered = first_kf_delivered.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            let mut rx_kfs = 0u64;
            let mut rx_deltas = 0u64;
            let mut corrupted = 0u64;
            let mut first_video_is_kf: Option<bool> = None;
            let mut voice_rx = 0u64;
            let mut last_voice_at: Option<StdInstant> = None;
            let mut max_voice_gap = Duration::ZERO;
            let mut e2e_delays = Vec::new();

            loop {
                let wake = loop {
                    match peer.poll_output() {
                        Ok(Output::Timeout(at)) => break at,
                        Ok(Output::Transmit(t)) => {
                            let _ = socket.try_send_to(&t.contents, t.destination);
                        }
                        Ok(Output::Event(Event::Connected)) => {
                            connected_tx.send_replace(true);
                        }
                        Ok(Output::Event(Event::MediaData(data))) => {
                            let received_at = StdInstant::now();
                            if data.mid == video_mid {
                                let is_kf = media::vp8_is_keyframe(&data.data);
                                if first_video_is_kf.is_none() {
                                    first_video_is_kf = Some(is_kf);
                                }
                                if let Some(idx) = vp8_frame_idx(&data.data)
                                    && verify_vp8_payload(&data.data, idx)
                                {
                                    if is_kf {
                                        rx_kfs += 1;
                                        first_kf_delivered.store(true, Ordering::Release);
                                    } else {
                                        rx_deltas += 1;
                                    }
                                    if let Some(sent_at) =
                                        sent_times.lock().unwrap().get(&idx).copied()
                                    {
                                        e2e_delays
                                            .push(received_at.saturating_duration_since(sent_at));
                                    }
                                    rx_video_total.fetch_add(1, Ordering::Relaxed);
                                } else {
                                    corrupted += 1;
                                }
                            } else if data.mid == audio_mid
                                && data.data.len() == 64
                                && data.data[0] == 0xfc
                                && data.data[1] == 0xc4
                            {
                                if let Some(prev) = last_voice_at {
                                    max_voice_gap = max_voice_gap
                                        .max(received_at.saturating_duration_since(prev));
                                }
                                last_voice_at = Some(received_at);
                                voice_rx += 1;
                            }
                        }
                        Ok(Output::Event(_)) => {}
                        Err(_) => {
                            return BrowserViewerReport {
                                rx_kfs,
                                rx_deltas,
                                corrupted,
                                first_video_is_kf,
                                voice_rx,
                                max_voice_gap,
                                e2e_delays,
                            };
                        }
                    }
                };
                tokio::select! {
                    res = socket.recv_from(&mut buf) => {
                        let Ok((n, src)) = res else { continue };
                        let mut now = StdInstant::now();
                        if let Ok(contents) = buf[..n].try_into() {
                            let _ = peer.handle_input(Input::Receive(
                                now,
                                Receive {
                                    proto: NetProtocol::Udp,
                                    source: src,
                                    destination: local,
                                    contents,
                                },
                            ));
                        }
                        for _ in 0..63 {
                            match socket.try_recv_from(&mut buf) {
                                Ok((n, src)) => {
                                    now = StdInstant::now();
                                    if let Ok(contents) = buf[..n].try_into() {
                                        let _ = peer.handle_input(Input::Receive(
                                            now,
                                            Receive {
                                                proto: NetProtocol::Udp,
                                                source: src,
                                                destination: local,
                                                contents,
                                            },
                                        ));
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                    }
                    _ = sleep_until(wake.into()) => {
                        let _ = peer.handle_input(Input::Timeout(StdInstant::now()));
                    }
                    _ = &mut viewer_stop_rx => break,
                }
            }

            BrowserViewerReport {
                rx_kfs,
                rx_deltas,
                corrupted,
                first_video_is_kf,
                voice_rx,
                max_voice_gap,
                e2e_delays,
            }
        })
    };

    timeout(WAIT, connected.wait_for(|c| *c)).await??;

    let total_kf_reqs = Arc::new(AtomicU64::new(0));
    let post_startup_kf_reqs = Arc::new(AtomicU64::new(0));
    let send_kf_flag = Arc::new(AtomicBool::new(true));
    let kf_task = {
        let conn = native_pub.clone();
        let total_reqs = total_kf_reqs.clone();
        let post_reqs = post_startup_kf_reqs.clone();
        let delivered = first_kf_delivered.clone();
        let flag = send_kf_flag.clone();
        tokio::spawn(async move {
            while control::next_keyframe(&conn).await.is_ok() {
                total_reqs.fetch_add(1, Ordering::Relaxed);
                if delivered.load(Ordering::Acquire) {
                    post_reqs.fetch_add(1, Ordering::Relaxed);
                }
                flag.store(true, Ordering::Relaxed);
            }
        })
    };

    let voice_stop = Arc::new(AtomicBool::new(false));
    let (voice_sent, voice_task) = spawn_voice_feeder(voice_pub.clone(), voice_stop.clone());

    let send_budget = Duration::from_millis(profile.send_budget_ms);
    let drain = Duration::from_millis(profile.drain_ms);
    let mut pace = interval(Duration::from_millis(profile.frame_interval_ms));
    pace.set_missed_tick_behavior(MissedTickBehavior::Delay);

    let mut sends = JoinSet::new();
    let mut sender_ok = 0u64;
    let mut sender_err = 0u64;
    let mut first_send_err: Option<String> = None;
    let mut seq = 0u8;

    for frame_idx in 0..profile.total_frames {
        pace.tick().await;
        while let Some(res) = sends.try_join_next() {
            record_send_result(res, &mut sender_ok, &mut sender_err, &mut first_send_err);
        }
        if sends.len() >= 16
            && let Some(res) = sends.join_next().await
        {
            record_send_result(res, &mut sender_ok, &mut sender_err, &mut first_send_err);
        }
        let requested_kf = send_kf_flag.swap(false, Ordering::Relaxed);
        let (is_kf, size) = browser_frame_plan(profile, frame_idx, requested_kf);
        let payload = make_vp8(frame_idx, is_kf, size);
        let unit = media::encode_video_codec(
            Codec::Vp8,
            VIDEO_TRACK,
            seq,
            u32::from(frame_idx) * 3000,
            is_kf,
            &payload,
        )?;
        seq = seq.wrapping_add(1);
        sent_times
            .lock()
            .unwrap()
            .insert(frame_idx, StdInstant::now());
        let conn = native_pub.clone();
        let deadline = Instant::now() + send_budget;
        sends.spawn(async move { frame::send_video(&conn, unit, deadline).await });
    }

    while let Some(res) = sends.join_next().await {
        record_send_result(res, &mut sender_ok, &mut sender_err, &mut first_send_err);
    }

    let drain_deadline = Instant::now() + drain;
    while Instant::now() < drain_deadline
        && rx_video_total.load(Ordering::Relaxed)
            < usize::from(profile.total_frames.saturating_sub(2))
    {
        sleep(Duration::from_millis(20)).await;
    }

    voice_stop.store(true, Ordering::Relaxed);
    let _ = timeout(WAIT, voice_task).await;
    sleep(viewer_rtt + Duration::from_millis(50)).await;
    let _ = viewer_stop_tx.send(());
    let mut report = timeout(WAIT, viewer_task).await??;
    let relay_drops = host.relay_drops().await?;
    let gw = gw_metrics.snapshot();
    let total_reqs = total_kf_reqs.load(Ordering::Relaxed);
    let post_reqs = post_startup_kf_reqs.load(Ordering::Relaxed);
    let voice_sent_total = voice_sent.load(Ordering::Relaxed);
    let (min_e2e, p95_e2e, max_e2e) = summarize_delays(&mut report.e2e_delays);
    let pub_stats = pub_proxy.stats();
    let br_stats = browser_proxy.stats();
    let measured_pub_rtt = native_pub.rtt();

    let diag = format!(
        "browser[{label}] rtt={viewer_rtt:?} pub_rtt={measured_pub_rtt:?} \
         sender=(ok={sender_ok},err={sender_err},first_err={first_send_err:?}) \
         relay=(read_drops={},full_drops={},delivery_drops={},unconfirmed={}) \
         gw=(watch_queue_drops={},order_gaps={},shed_events={},shed_frames={},kf_reqs={},bwe_kbps={}) \
         pub_kf_reqs=(total={total_reqs},post_startup={post_reqs}) \
         viewer=(kfs={},deltas={},corrupted={},first_kf={:?}) \
         voice=(sent={voice_sent_total},rx={},max_gap={:?}) \
         e2e=(min={min_e2e:?},p95={p95_e2e:?},max={max_e2e:?}) \
         proxy=(pub_pkts={}/{},pub_drops={}/{},pub_buf={}/{},br_pkts={}/{},br_drops={}/{},br_buf={}/{})",
        relay_drops.relay_read_drops,
        relay_drops.relay_full_drops,
        relay_drops.relay_delivery_drops,
        relay_drops.relay_unconfirmed_deliveries,
        gw.watch_queue_drops,
        gw.watch_order_gaps,
        gw.shed_events,
        gw.shed_frames,
        gw.watch_keyframe_requests,
        gw.viewer_bwe_kbps,
        report.rx_kfs,
        report.rx_deltas,
        report.corrupted,
        report.first_video_is_kf,
        report.voice_rx,
        report.max_voice_gap,
        pub_stats.up_packets,
        pub_stats.down_packets,
        pub_stats.up_drops,
        pub_stats.down_drops,
        pub_stats.recv_buf_bytes,
        pub_stats.send_buf_bytes,
        br_stats.up_packets,
        br_stats.down_packets,
        br_stats.up_drops,
        br_stats.down_drops,
        br_stats.recv_buf_bytes,
        br_stats.send_buf_bytes,
        label = profile.label,
    );
    eprintln!("{diag}");

    kf_task.abort();
    native_pub.close(0u8.into(), b"done");
    voice_pub.close(0u8.into(), b"done");
    pub_ep.close(0u8.into(), b"done");
    voice_ep.close(0u8.into(), b"done");
    drop(gateway);
    drop(browser_proxy);
    drop(pub_proxy);
    host.shutdown().await;

    let min_expected_one_way =
        ((pub_rtt + viewer_rtt) / 2).saturating_sub(Duration::from_millis(12));
    ensure!(
        pub_stats.up_packets > 50
            && pub_stats.down_packets > 20
            && br_stats.up_packets > 20
            && br_stats.down_packets > 100,
        "controlled-RTT proxy did not carry full bidirectional WebRTC traffic: {diag}"
    );
    ensure!(
        pub_stats.total_drops() == 0 && br_stats.total_drops() == 0,
        "controlled-RTT proxy dropped UDP packets: {diag}"
    );
    ensure!(
        min_e2e >= min_expected_one_way,
        "measured browser e2e delay below controlled one-way floor ({min_expected_one_way:?}): {diag}"
    );
    ensure!(
        sender_err <= profile.max_sender_err,
        "publisher frame::send_video failures exceeded bound ({}): {diag}",
        profile.max_sender_err
    );
    ensure!(
        report.corrupted == 0,
        "browser viewer received corrupted VP8 payload: {diag}"
    );
    ensure!(
        report.first_video_is_kf == Some(true),
        "browser viewer did not start on a keyframe: {diag}"
    );
    ensure!(
        relay_drops.relay_full_drops == 0,
        "relay backpressure queue overflowed feeding WebRTC gateway: {diag}"
    );
    let total_relay_drops = relay_drops.relay_read_drops + relay_drops.relay_delivery_drops;
    ensure!(
        total_relay_drops <= profile.max_relay_drops,
        "relay read/delivery drops feeding WebRTC gateway exceeded bound ({}): {diag}",
        profile.max_relay_drops
    );
    ensure!(
        relay_drops.relay_unconfirmed_deliveries <= profile.max_unconfirmed_deliveries,
        "relay unconfirmed ACK deliveries feeding WebRTC gateway exceeded bound ({}): {diag}",
        profile.max_unconfirmed_deliveries
    );
    ensure!(
        report.rx_kfs >= profile.min_kfs,
        "expected initial + periodic large keyframes delivered to browser viewer (need >={}): {diag}",
        profile.min_kfs
    );
    ensure!(
        report.rx_deltas >= profile.min_deltas,
        "expected deltas to pass without shedding loop under controlled RTT (need >={}): {diag}",
        profile.min_deltas
    );
    ensure!(
        total_reqs <= 3 && post_reqs <= 2,
        "expected no keyframe-request storm under controlled RTT: {diag}"
    );
    ensure!(
        report.voice_rx >= 60 && report.voice_rx * 100 >= voice_sent_total * 85,
        "simultaneous browser voice packet delivery fell below threshold: {diag}"
    );
    ensure!(
        report.max_voice_gap < Duration::from_millis(500),
        "browser voice gap stalled during periodic large keyframes: {diag}"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// CI-deterministic default integration tests (20, 50, 80 and 120 ms RTT)
// Run all RTT points before asserting so failures always show the full matrix.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_viewer_frame_delivery_and_voice_across_controlled_rtt() -> Result<()> {
    // Periodic 140 KB keyframes stay above LARGE_KEYFRAME_BYTES (96 KiB) so
    // they exercise the relay's keyframe budget and WAN ACK grace while keeping
    // bursts within Linux's default ~208 KB UDP rmem_max and debug CI CPU.
    let profile = NativeProfile {
        label: "ci",
        total_frames: 55,
        frame_interval_ms: 50,
        delta_bytes: 40_000,
        periodic_kf_bytes: 140_000,
        periodic_kf_stride: 15,
        min_kfs: 4,
        min_deltas: if cfg!(debug_assertions) { 47 } else { 51 },
        max_sender_err: if cfg!(debug_assertions) { 1 } else { 0 },
        max_relay_drops: if cfg!(debug_assertions) { 2 } else { 0 },
        max_unconfirmed_deliveries: if cfg!(debug_assertions) { 2 } else { 0 },
        max_stream_errs: if cfg!(debug_assertions) { 2 } else { 0 },
        max_post_startup_kf_reqs: if cfg!(debug_assertions) { 1 } else { 0 },
    };
    bounded(async {
        let mut failures = Vec::new();
        for rtt_ms in RTT_MS_MATRIX {
            if let Err(err) = run_native_rtt_case(Duration::from_millis(rtt_ms), profile).await {
                failures.push(format!("native {rtt_ms}ms: {err:#}"));
            }
        }
        ensure!(
            failures.is_empty(),
            "native controlled-RTT matrix failures:\n{}",
            failures.join("\n")
        );
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn browser_viewer_video_and_voice_over_controlled_rtt() -> Result<()> {
    // Periodic 160 KB keyframes (> 96 KiB LARGE_KEYFRAME_BYTES, ~135 RTP
    // packets) and 64 KB deltas exercise str0m fragmentation, TWCC/RTCP, relay
    // budgets and simultaneous voice across 20, 50, 80 and 120 ms RTT cleanly
    // on both debug Windows and Linux containers (~208 KB default rmem_max).
    let (frame_interval_ms, send_budget_ms, drain_ms) = if cfg!(debug_assertions) {
        (65, 1000, 2000)
    } else {
        (33, 350, 1200)
    };
    let profile = BrowserProfile {
        label: "ci",
        pub_rtt_ms: 20,
        total_frames: 55,
        frame_interval_ms,
        send_budget_ms,
        drain_ms,
        delta_bytes: 64_000,
        periodic_kf_bytes: 160_000,
        periodic_kf_stride: 18,
        min_kfs: 4,
        min_deltas: 45,
        max_sender_err: if cfg!(debug_assertions) { 1 } else { 0 },
        max_relay_drops: if cfg!(debug_assertions) { 2 } else { 0 },
        max_unconfirmed_deliveries: if cfg!(debug_assertions) { 2 } else { 0 },
    };
    bounded(async {
        let mut failures = Vec::new();
        for rtt_ms in RTT_MS_MATRIX {
            if let Err(err) = run_browser_rtt_case(Duration::from_millis(rtt_ms), profile).await {
                failures.push(format!("browser {rtt_ms}ms: {err:#}"));
            }
        }
        ensure!(
            failures.is_empty(),
            "browser controlled-RTT matrix failures:\n{}",
            failures.join("\n")
        );
        Ok(())
    })
    .await
}

// ---------------------------------------------------------------------------
// Dedicated release-mode high-bitrate 4K-sized periodic-keyframe RTT stress
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "load-sensitive 4K-sized RTT benchmark; run with cargo test --locked --release --test rtt_delivery -- --ignored --nocapture"]
async fn high_bitrate_4k_keyframes_over_controlled_rtt_release() -> Result<()> {
    let native_profile = NativeProfile {
        label: "4k-release",
        total_frames: 60,
        frame_interval_ms: 33,
        delta_bytes: 96_000,
        periodic_kf_bytes: 350_000,
        periodic_kf_stride: 20,
        min_kfs: 3,
        min_deltas: 52,
        max_sender_err: 0,
        max_relay_drops: 2,
        max_unconfirmed_deliveries: 2,
        max_stream_errs: 2,
        max_post_startup_kf_reqs: 1,
    };
    let browser_profile = BrowserProfile {
        label: "4k-release",
        pub_rtt_ms: 40,
        total_frames: 60,
        frame_interval_ms: 33,
        send_budget_ms: 400,
        drain_ms: 1500,
        delta_bytes: 118_000,
        periodic_kf_bytes: 500_000,
        periodic_kf_stride: 20,
        min_kfs: 3,
        min_deltas: 45,
        max_sender_err: 0,
        max_relay_drops: 2,
        max_unconfirmed_deliveries: 2,
    };
    bounded(async {
        let mut failures = Vec::new();
        for rtt_ms in RTT_MS_MATRIX {
            if let Err(err) =
                run_native_rtt_case(Duration::from_millis(rtt_ms), native_profile).await
            {
                failures.push(format!("native-4k {rtt_ms}ms: {err:#}"));
            }
            if let Err(err) =
                run_browser_rtt_case(Duration::from_millis(rtt_ms), browser_profile).await
            {
                failures.push(format!("browser-4k {rtt_ms}ms: {err:#}"));
            }
        }
        ensure!(
            failures.is_empty(),
            "4K controlled-RTT matrix failures:\n{}",
            failures.join("\n")
        );
        Ok(())
    })
    .await
}

// ---------------------------------------------------------------------------
// Opt-in constrained uplink stress: 120 ms UDP, 2 Mbps, 65 ms shallow FIFO.
// Verifies that voice gaps stay bounded during video keyframe startup even
// with the 128 KiB initial UDP video cwnd (`client::connect_video_publisher`).
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "opt-in constrained uplink stress; run with cargo test --locked --release --test rtt_delivery constrained_uplink_120ms_2mbps -- --ignored --nocapture"]
async fn constrained_uplink_120ms_2mbps_keeps_voice_bounded_during_keyframe_startup() -> Result<()>
{
    bounded(async {
        let uplink_rtt = Duration::from_millis(120);
        let uplink_cap = UplinkCap {
            rate_kbps: 2_000,
            max_queue: Duration::from_millis(65),
        };
        let host = Host::start().await?;
        let alice = host.member("Alice").await?;
        let bob = host.member("Bob").await?;

        let uplink_proxy = UdpRttProxy::start_with_uplink_cap(host.addr, uplink_rtt, uplink_cap)?;
        let pin = identity::fingerprint(&host.dir.join("client"))?;

        // Connect video publisher using the real shipping video transport
        // (`UDP_VIDEO_INITIAL_WINDOW = 128 KiB`, `send_fairness = false`) over
        // the shared 120 ms / 2 Mbps / 65 ms shallow uplink.
        let (pub_ep, native_pub) = noise_relay::client::connect_video_publisher(
            &uplink_proxy.addr().to_string(),
            pin,
            NativeTransport::Udp,
        )
        .await?;
        call(
            &native_pub,
            Some(&alice),
            "media",
            json!({"channel": CHANNEL, "role": {"kind":"video","track":VIDEO_TRACK,"codec":"vp8"}}),
        )
        .await?;
        let _ = control::video_target(&native_pub, 1_400).await?;

        // Voice shares the exact same 2 Mbps shallow uplink proxy.
        let (voice_ep, voice_pub) = host
            .native_via(
                uplink_proxy.addr(),
                &alice,
                json!({"kind":"audio","track":VOICE_TRACK,"codec":"opus"}),
            )
            .await?;

        // Viewer sits on fast local loopback so all bottleneck/queueing effects
        // come strictly from the constrained 120 ms / 2 Mbps publisher uplink.
        let (viewer_ep, native_viewer) = host
            .native_via(
                host.addr,
                &bob,
                json!({"kind":"watch","tracks":[VIDEO_TRACK, VOICE_TRACK]}),
            )
            .await?;

        timeout(WAIT, control::next_keyframe(&native_pub)).await??;

        let measured_pub_rtt = native_pub.rtt();
        let pub_cwnd_start = native_pub.stats().path.cwnd;
        ensure!(
            measured_pub_rtt >= uplink_rtt * 3 / 4,
            "constrained uplink RTT did not reflect 120 ms proxy: measured={measured_pub_rtt:?}"
        );
        ensure!(
            pub_cwnd_start >= 64 * 1024,
            "expected video publisher initial cwnd to reflect 128 KiB transport config: cwnd={pub_cwnd_start}"
        );

        let first_kf_delivered = Arc::new(AtomicBool::new(false));
        let total_kf_reqs = Arc::new(AtomicU64::new(0));
        let post_startup_kf_reqs = Arc::new(AtomicU64::new(0));
        let send_kf_flag = Arc::new(AtomicBool::new(false));
        let kf_task = {
            let conn = native_pub.clone();
            let total_reqs = total_kf_reqs.clone();
            let post_reqs = post_startup_kf_reqs.clone();
            let delivered = first_kf_delivered.clone();
            let flag = send_kf_flag.clone();
            tokio::spawn(async move {
                while control::next_keyframe(&conn).await.is_ok() {
                    total_reqs.fetch_add(1, Ordering::Relaxed);
                    if delivered.load(Ordering::Acquire) {
                        post_reqs.fetch_add(1, Ordering::Relaxed);
                    }
                    flag.store(true, Ordering::Relaxed);
                }
            })
        };

        let video_started_at: Arc<Mutex<Option<StdInstant>>> = Arc::new(Mutex::new(None));
        let sent_times: Arc<Mutex<HashMap<u16, StdInstant>>> = Arc::new(Mutex::new(HashMap::new()));
        let rx_video_total = Arc::new(AtomicUsize::new(0));
        let (viewer_stop_tx, mut viewer_stop_rx) = oneshot::channel::<()>();

        struct ConstrainedReport {
            rx_kfs: u64,
            rx_deltas: u64,
            stream_errors: u64,
            corrupted: u64,
            first_kf_delay: Option<Duration>,
            voice_rx: u64,
            startup_voice_max_gap: Duration,
            overall_voice_max_gap: Duration,
            e2e_delays: Vec<Duration>,
        }

        let viewer_task = {
            let conn = native_viewer.clone();
            let sent_times = sent_times.clone();
            let video_started_at = video_started_at.clone();
            let rx_video_total = rx_video_total.clone();
            let first_kf_delivered = first_kf_delivered.clone();
            tokio::spawn(async move {
                let mut reads = JoinSet::new();
                let mut rx_kfs = 0u64;
                let mut rx_deltas = 0u64;
                let mut stream_errors = 0u64;
                let mut corrupted = 0u64;
                let mut first_kf_delay: Option<Duration> = None;
                let mut voice_rx = 0u64;
                let mut last_voice_at: Option<StdInstant> = None;
                let mut startup_voice_max_gap = Duration::ZERO;
                let mut overall_voice_max_gap = Duration::ZERO;
                let mut e2e_delays = Vec::new();

                loop {
                    tokio::select! {
                        res = conn.accept_uni() => {
                            match res {
                                Ok(mut stream) => {
                                    reads.spawn(async move {
                                        let res = stream.read_to_end(frame::MAX_FRAME).await;
                                        (res, StdInstant::now())
                                    });
                                }
                                Err(_) => break,
                            }
                        }
                        Some(joined) = reads.join_next(), if !reads.is_empty() => {
                            match joined {
                                Ok((Ok(raw), received_at)) => {
                                    match media::decode(Bytes::from(raw)) {
                                        Ok(unit) if unit.track == VIDEO_TRACK && unit.kind == Kind::Video => {
                                            if let Some(idx) = vp8_frame_idx(&unit.payload)
                                                && verify_vp8_payload(&unit.payload, idx)
                                            {
                                                if unit.keyframe {
                                                    rx_kfs += 1;
                                                    if first_kf_delay.is_none()
                                                        && let Some(started) = *video_started_at.lock().unwrap()
                                                    {
                                                        first_kf_delay = Some(
                                                            received_at.saturating_duration_since(started),
                                                        );
                                                    }
                                                    first_kf_delivered.store(true, Ordering::Release);
                                                } else {
                                                    rx_deltas += 1;
                                                }
                                                if let Some(sent_at) = sent_times.lock().unwrap().get(&idx).copied() {
                                                    e2e_delays.push(received_at.saturating_duration_since(sent_at));
                                                }
                                                rx_video_total.fetch_add(1, Ordering::Relaxed);
                                            } else {
                                                corrupted += 1;
                                            }
                                        }
                                        _ => corrupted += 1,
                                    }
                                }
                                Ok((Err(_), _)) | Err(_) => {
                                    stream_errors += 1;
                                }
                            }
                        }
                        res = conn.read_datagram() => {
                            match res {
                                Ok(raw) => {
                                    if let Ok(unit) = media::decode(raw)
                                        && unit.track == VOICE_TRACK
                                        && unit.kind == Kind::Audio
                                        && unit.payload.len() == 64
                                        && unit.payload[0] == 0xfc
                                        && unit.payload[1] == 0xc4
                                    {
                                        let now = StdInstant::now();
                                        if let Some(prev) = last_voice_at {
                                            let gap = now.saturating_duration_since(prev);
                                            overall_voice_max_gap = overall_voice_max_gap.max(gap);
                                            if let Some(started) = *video_started_at.lock().unwrap()
                                                && now >= started
                                                && now.saturating_duration_since(started) <= Duration::from_millis(1500)
                                            {
                                                startup_voice_max_gap = startup_voice_max_gap.max(gap);
                                            }
                                        }
                                        last_voice_at = Some(now);
                                        voice_rx += 1;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        _ = &mut viewer_stop_rx => break,
                    }
                }

                ConstrainedReport {
                    rx_kfs,
                    rx_deltas,
                    stream_errors,
                    corrupted,
                    first_kf_delay,
                    voice_rx,
                    startup_voice_max_gap,
                    overall_voice_max_gap,
                    e2e_delays,
                }
            })
        };

        // Establish steady 20 ms voice flow BEFORE video keyframe startup so
        // startup voice gaps reflect real voice-under-video contention.
        let voice_stop = Arc::new(AtomicBool::new(false));
        let (voice_sent, voice_task) = spawn_voice_feeder(voice_pub.clone(), voice_stop.clone());
        sleep(Duration::from_millis(300)).await;

        // Proportionate ~1.2 Mbps video stream at 20 fps (50 ms spacing, 4.0 s):
        // 28 KB startup and periodic keyframes (~1.7x the 16.25 KB shallow FIFO,
        // exercising 128 KiB initial cwnd overshoot) and 6.5 KB deltas (~1.04 Mbps).
        let total_frames: u16 = 80;
        let send_budget = Duration::from_millis(500);
        let mut pace = interval(Duration::from_millis(50));
        pace.set_missed_tick_behavior(MissedTickBehavior::Delay);

        *video_started_at.lock().unwrap() = Some(StdInstant::now());
        let mut sends = JoinSet::new();
        let mut sender_ok = 0u64;
        let mut sender_err = 0u64;
        let mut first_send_err: Option<String> = None;
        let mut seq = 0u8;

        for frame_idx in 0..total_frames {
            pace.tick().await;
            while let Some(res) = sends.try_join_next() {
                record_send_result(res, &mut sender_ok, &mut sender_err, &mut first_send_err);
            }
            if sends.len() >= 16
                && let Some(res) = sends.join_next().await
            {
                record_send_result(res, &mut sender_ok, &mut sender_err, &mut first_send_err);
            }
            let extra_kf = send_kf_flag.swap(false, Ordering::Relaxed);
            let is_kf = frame_idx == 0 || frame_idx % 20 == 0 || extra_kf;
            let size = if is_kf { 28_000 } else { 6_500 };
            let payload = make_vp8(frame_idx, is_kf, size);
            let unit = media::encode_video_codec(
                Codec::Vp8,
                VIDEO_TRACK,
                seq,
                u32::from(frame_idx) * 4500,
                is_kf,
                &payload,
            )?;
            seq = seq.wrapping_add(1);
            sent_times
                .lock()
                .unwrap()
                .insert(frame_idx, StdInstant::now());
            let conn = native_pub.clone();
            let deadline = Instant::now() + send_budget;
            sends.spawn(async move { frame::send_video(&conn, unit, deadline).await });
        }

        while let Some(res) = sends.join_next().await {
            record_send_result(res, &mut sender_ok, &mut sender_err, &mut first_send_err);
        }

        let drain_deadline = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < drain_deadline
            && rx_video_total.load(Ordering::Relaxed) < usize::from(total_frames)
        {
            sleep(Duration::from_millis(20)).await;
        }

        voice_stop.store(true, Ordering::Relaxed);
        let _ = timeout(WAIT, voice_task).await;
        sleep(uplink_rtt + Duration::from_millis(50)).await;
        let _ = viewer_stop_tx.send(());
        let mut report = timeout(WAIT, viewer_task).await??;
        let relay_drops = host.relay_drops().await?;
        let pub_stats_end = native_pub.stats();
        let total_reqs = total_kf_reqs.load(Ordering::Relaxed);
        let post_reqs = post_startup_kf_reqs.load(Ordering::Relaxed);
        let voice_sent_total = voice_sent.load(Ordering::Relaxed);
        let (min_e2e, p95_e2e, max_e2e) = summarize_delays(&mut report.e2e_delays);
        let up_stats = uplink_proxy.stats();

        let diag = format!(
            "constrained_uplink[120ms/2Mbps/65ms-fifo] pub_rtt={measured_pub_rtt:?} \
             cwnd=(start={pub_cwnd_start},end={},lost_pkts={},cong_events={}) \
             uplink=(pkts={}/{},tail_drops={},sock_drops={}/{},max_q_ms={},buf={}/{}) \
             sender=(ok={sender_ok},err={sender_err},first_err={first_send_err:?}) \
             relay=(read_drops={},full_drops={},delivery_drops={},unconfirmed={}) \
             kf_reqs=(total={total_reqs},post_startup={post_reqs}) \
             viewer=(kfs={},deltas={},stream_errs={},corrupted={},first_kf={:?}) \
             voice=(sent={voice_sent_total},rx={},startup_max_gap={:?},overall_max_gap={:?}) \
             e2e=(min={min_e2e:?},p95={p95_e2e:?},max={max_e2e:?})",
            pub_stats_end.path.cwnd,
            pub_stats_end.path.lost_packets,
            pub_stats_end.path.congestion_events,
            up_stats.up_packets,
            up_stats.down_packets,
            up_stats.up_tail_drops,
            up_stats.up_drops,
            up_stats.down_drops,
            up_stats.max_up_queue_ms,
            up_stats.recv_buf_bytes,
            up_stats.send_buf_bytes,
            relay_drops.relay_read_drops,
            relay_drops.relay_full_drops,
            relay_drops.relay_delivery_drops,
            relay_drops.relay_unconfirmed_deliveries,
            report.rx_kfs,
            report.rx_deltas,
            report.stream_errors,
            report.corrupted,
            report.first_kf_delay,
            report.voice_rx,
            report.startup_voice_max_gap,
            report.overall_voice_max_gap,
        );
        eprintln!("{diag}");

        kf_task.abort();
        native_pub.close(0u8.into(), b"done");
        voice_pub.close(0u8.into(), b"done");
        native_viewer.close(0u8.into(), b"done");
        pub_ep.close(0u8.into(), b"done");
        voice_ep.close(0u8.into(), b"done");
        viewer_ep.close(0u8.into(), b"done");
        drop(uplink_proxy);
        host.shutdown().await;

        ensure!(
            up_stats.up_packets > 100 && up_stats.down_packets > 50,
            "constrained uplink proxy did not carry bidirectional media traffic: {diag}"
        );
        ensure!(
            up_stats.total_drops() == 0,
            "constrained uplink proxy hit OS socket drops (distinct from FIFO tail drops): {diag}"
        );
        ensure!(
            report.corrupted == 0,
            "viewer received corrupted payload on constrained uplink: {diag}"
        );
        ensure!(
            relay_drops.relay_full_drops == 0,
            "relay backpressure queue overflowed on constrained uplink: {diag}"
        );
        ensure!(
            report.first_kf_delay.is_some_and(|d| d <= Duration::from_secs(2)),
            "startup keyframe recovery exceeded 2 s bound on 120 ms / 2 Mbps shallow uplink: {diag}"
        );
        ensure!(
            report.rx_kfs >= 2,
            "expected startup and periodic keyframes delivered over 2 Mbps uplink: {diag}"
        );
        ensure!(
            report.rx_deltas >= 45,
            "expected proportionate video deltas to deliver over 2 Mbps uplink: {diag}"
        );
        ensure!(
            report.voice_rx >= 150 && report.voice_rx * 100 >= voice_sent_total * 85,
            "simultaneous voice delivery fell below bound on 2 Mbps uplink: {diag}"
        );
        ensure!(
            report.startup_voice_max_gap < Duration::from_millis(300)
                && report.overall_voice_max_gap < Duration::from_millis(300),
            "voice gap exceeded 300 ms bound during video keyframe startup on 120 ms / 2 Mbps shallow uplink: {diag}"
        );
        Ok(())
    })
    .await
}
