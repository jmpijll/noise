//! End-to-end tests of the WebRTC gateway: str0m peers stand in for browsers
//! and exchange Opus and VP8 media with native relay sessions on a real host.
//!
//! No external network: every socket binds 127.0.0.1. Every wait is bounded.
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use noise_relay::{
    accounts, frame,
    identity::{self},
    product,
    rtc::{self, Direction, Kind, TrackMap, media},
    transport,
};
use quinn::{Connection, Endpoint};
use serde_json::{Value, json};
use str0m::{
    Candidate, Event, Input, Output, Rtc,
    bwe::BweKind,
    change::SdpAnswer,
    format::Codec,
    media::{Direction as Flow, MediaKind, MediaTime, Mid},
    net::{Protocol, Receive},
};
use tempfile::TempDir;
use tokio::{
    net::UdpSocket,
    sync::{mpsc, watch},
    task::JoinHandle,
    time::{sleep, timeout},
};

const WAIT: Duration = Duration::from_secs(10);
const TEST_LIMIT: Duration = Duration::from_secs(120);
const CHANNEL: i64 = accounts::GENERAL_VOICE;

#[path = "support/host_basics.rs"]
mod host_basics;
#[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
#[path = "support/native_switch.rs"]
mod native_switch;
use host_basics::{bounded, hour_from_now, random_secret};

struct Host {
    _temp: TempDir,
    dir: PathBuf,
    addr: SocketAddr,
    endpoint: Endpoint,
    _task: JoinHandle<Result<()>>,
    owner: Connection,
    owner_session: String,
}

async fn connect(dir: &Path, addr: SocketAddr) -> Result<(Endpoint, Connection)> {
    let pin = identity::fingerprint(&dir.join("client"))?;
    let endpoint = transport::client(addr, identity::pinned_client_config(pin)?)?;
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
        Self::start_with(None).await
    }

    /// A host with an operator video budget in kbps.
    async fn start_with(budget: Option<u32>) -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("state");
        identity::initialize(&dir)?;
        let mut db = product::open_store(&dir, true)?;
        let invite = accounts::bootstrap(&mut db)?["invite"]
            .as_str()
            .context("invite")?
            .to_owned();
        drop(db);
        let endpoint = transport::server("127.0.0.1:0".parse()?, identity::server_config(&dir)?)?;
        let addr = endpoint.local_addr()?;
        let (serving, owned) = (endpoint.clone(), dir.clone());
        let task = tokio::spawn(async move { product::serve(serving, &owned, budget).await });
        let (_client, owner) = connect(&dir, addr).await?;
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
            _task: task,
            owner,
            owner_session,
        })
    }

    /// A new member; returns their session.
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

    async fn gateway(&self, configure: impl FnOnce(&mut rtc::RtcConfig)) -> Result<rtc::Gateway> {
        let any: SocketAddr = "127.0.0.1:0".parse()?;
        let mut config = rtc::RtcConfig::new(any, any);
        configure(&mut config);
        let pin = identity::fingerprint(&self.dir.join("client"))?;
        let upstream = rtc::Upstream {
            endpoint: transport::client(self.addr, identity::pinned_client_config(pin)?)?,
            addr: self.addr,
            server_name: identity::SERVER_NAME.to_owned(),
        };
        rtc::Gateway::bind(config, upstream).await
    }

    /// A native relay session joined through the product endpoint.
    async fn native(&self, session: &str, role: Value) -> Result<Connection> {
        let (_endpoint, conn) = connect(&self.dir, self.addr).await?;
        call(
            &conn,
            Some(session),
            "media",
            json!({"channel": CHANNEL, "role": role}),
        )
        .await?;
        Ok(conn)
    }
}

/// A str0m peer that behaves as a browser: full ICE, offerer, own socket.
struct Browser {
    mids: Vec<Mid>,
    write: mpsc::UnboundedSender<(Mid, Vec<u8>)>,
    received: mpsc::UnboundedReceiver<(Mid, Vec<u8>)>,
    connected: watch::Receiver<bool>,
    /// Set once the peer saw the remote close the connection.
    closed: watch::Receiver<bool>,
    /// Close the peer connection as `pc.close()` does.
    close: Arc<tokio::sync::Notify>,
    keyframe_requests: mpsc::UnboundedReceiver<Mid>,
    /// The latest REMB the gateway sent this peer, in kbps.
    remb: watch::Receiver<Option<u64>>,
    task: JoinHandle<()>,
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn str0m_config() -> str0m::RtcConfig {
    str0m::RtcConfig::new().set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
}

/// Build an offer for `entries`, have the gateway answer it, then run the peer.
async fn browser(
    gateway: &rtc::Gateway,
    session: &str,
    entries: &[(Direction, Kind, u8)],
) -> Result<Browser> {
    browser_with(gateway, session, entries, None).await
}

/// As `browser`, with an explicit codec for every video m-line.
async fn browser_with(
    gateway: &rtc::Gateway,
    session: &str,
    entries: &[(Direction, Kind, u8)],
    video_codec: Option<rtc::Codec>,
) -> Result<Browser> {
    browser_with_metadata(gateway, session, entries, video_codec, &[], &[]).await
}

async fn browser_with_metadata(
    gateway: &rtc::Gateway,
    session: &str,
    entries: &[(Direction, Kind, u8)],
    video_codec: Option<rtc::Codec>,
    audio_sources: &[(u8, rtc::AudioSource)],
    pins: &[(u8, u64)],
) -> Result<Browser> {
    let config = str0m_config().enable_av1(true);
    let (browser, _) =
        connect_browser(gateway, session, entries, video_codec, audio_sources, pins, config).await?;
    Ok(browser)
}

#[allow(clippy::too_many_arguments)] // test harness wiring
async fn run_browser(
    mut peer: Rtc,
    socket: UdpSocket,
    mut writes: mpsc::UnboundedReceiver<(Mid, Vec<u8>)>,
    deliver: mpsc::UnboundedSender<(Mid, Vec<u8>)>,
    connected: watch::Sender<bool>,
    keyframe_requests: mpsc::UnboundedSender<Mid>,
    closed: watch::Sender<bool>,
    close: Arc<tokio::sync::Notify>,
    remb: watch::Sender<Option<u64>>,
) {
    let local = socket.local_addr().unwrap();
    let mut buffer = vec![0u8; 2048];
    let mut clocks: HashMap<Mid, u64> = HashMap::new();
    let start = Instant::now();
    loop {
        let wake = loop {
            match peer.poll_output() {
                Ok(Output::Timeout(at)) => break at,
                Ok(Output::Transmit(t)) => {
                    let _ = socket.try_send_to(&t.contents, t.destination);
                }
                Ok(Output::Event(Event::Connected)) => {
                    connected.send_replace(true);
                }
                Ok(Output::Event(Event::MediaData(data))) => {
                    let _ = deliver.send((data.mid, data.data.to_vec()));
                }
                Ok(Output::Event(Event::KeyframeRequest(request))) => {
                    let _ = keyframe_requests.send(request.mid);
                }
                Ok(Output::Event(Event::Closed)) => {
                    closed.send_replace(true);
                }
                Ok(Output::Event(Event::EgressBitrateEstimate(BweKind::Remb {
                    estimate, ..
                }))) => {
                    remb.send_replace(Some(estimate.as_u64() / 1000));
                }
                Ok(Output::Event(_)) => {}
                Err(_) => return,
            }
        };
        tokio::select! {
            received = socket.recv_from(&mut buffer) => {
                let Ok((n, source)) = received else { continue };
                let Ok(contents) = buffer[..n].try_into() else { continue };
                let _ = peer.handle_input(Input::Receive(Instant::now(),
                    Receive { proto: Protocol::Udp, source, destination: local, contents }));
            }
            _ = close.notified() => {
                let _ = peer.close();
            }
            Some((mid, data)) = writes.recv() => {
                let Some(writer) = peer.writer(mid) else { continue };
                let Some(params) = writer
                    .payload_params()
                    .find(|p| matches!(p.spec().codec, Codec::Opus | Codec::Vp8 | Codec::Av1 | Codec::H264 | Codec::H265 | Codec::Vp9))
                else { continue };
                let (pt, rate) = (params.pt(), params.spec().clock_rate);
                // Media time advances with the wall clock, as a real capturer's would.
                let elapsed = start.elapsed().as_micros() as u64 * u64::from(rate.get()) / 1_000_000;
                let time = clocks.entry(mid).or_default();
                *time = (*time + 1).max(elapsed);
                let _ = writer.write(pt, Instant::now(), MediaTime::new(*time, rate), data);
            }
            _ = tokio::time::sleep_until(wake.into()) => {
                let _ = peer.handle_input(Input::Timeout(Instant::now()));
            }
        }
    }
}

impl Browser {
    async fn wait_connected(&mut self) -> Result<()> {
        timeout(WAIT, self.connected.wait_for(|c| *c))
            .await
            .context("browser never connected")??;
        Ok(())
    }
}

/// An Opus packet: a real 20 ms CELT TOC byte followed by an identifying body.
fn opus(tag: u8, n: u16) -> Vec<u8> {
    let mut packet = vec![0xfc, tag];
    packet.extend_from_slice(&n.to_be_bytes());
    packet.extend(std::iter::repeat_n(tag, 60));
    packet
}

/// A VP8 frame: key frames carry a real 320x240 key frame header. Large enough
/// to span several RTP packets.
fn vp8(n: u16, key: bool) -> Vec<u8> {
    let mut frame = if key {
        vec![0x50, 0x2a, 0x00, 0x9d, 0x01, 0x2a, 0x40, 0x01, 0xf0, 0x00]
    } else {
        vec![0x51, 0x2a, 0x00]
    };
    frame.extend_from_slice(&n.to_be_bytes());
    frame.extend((0..3000u32).map(|i| (i as u8) ^ (n as u8)));
    frame
}

/// Collect deliveries per mid until `done` holds or the wait elapses.
async fn collect(
    browser: &mut Browser,
    mut done: impl FnMut(&HashMap<Mid, Vec<Vec<u8>>>) -> bool,
) -> HashMap<Mid, Vec<Vec<u8>>> {
    let mut seen: HashMap<Mid, Vec<Vec<u8>>> = HashMap::new();
    let deadline = tokio::time::Instant::now() + WAIT;
    while !done(&seen) {
        match tokio::time::timeout_at(deadline, browser.received.recv()).await {
            Ok(Some((mid, data))) => seen.entry(mid).or_default().push(data),
            _ => break,
        }
    }
    seen
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn address_refresh_changes_new_answers_and_keeps_connected_audio() -> Result<()> {
    bounded(async {
        let host = Host::start().await?;
        let gateway = host.gateway(|_| ()).await?;
        let from = host.member("Talker").await?;
        let to = host.member("Listener").await?;
        let later = host.member("Later").await?;
        let original = gateway.public_addr();
        let watching = [(Direction::Watch, Kind::Audio, 1)];
        let pending = SocketAddr::from(([0, 0, 0, 0], original.port()));
        gateway.set_public_addr(pending)?;
        assert!(browser(&gateway, &to, &watching).await.is_err());
        gateway.set_public_addr(original)?;
        let mut viewer = browser(&gateway, &to, &watching).await?;
        let mut publisher = browser(&gateway, &from, &[(Direction::Publish, Kind::Audio, 1)]).await?;
        viewer.wait_connected().await?;
        publisher.wait_connected().await?;

        let next = SocketAddr::from(([127, 0, 0, 2], original.port()));
        gateway.set_public_addr(next)?;
        let (_new_browser, sdp) = connect_browser(
            &gateway, &later, &watching, None, &[], &[], str0m_config(),
        ).await?;
        assert!(sdp.lines().any(|line| line.starts_with("a=candidate:")
            && line.contains(&format!("127.0.0.2 {} typ host", original.port()))));
        let mid = viewer.mids[0];
        for n in 0..30 {
            publisher.write.send((publisher.mids[0], opus(0xa1, n)))?;
            sleep(Duration::from_millis(20)).await;
        }
        let seen = collect(&mut viewer, |packets| packets.get(&mid).is_some_and(|p| p.len() >= 5)).await;
        assert!(seen.get(&mid).is_some_and(|packets| packets.len() >= 5));
        Ok(())
    }).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn browsers_exchange_opus_and_vp8_with_native_relay() -> Result<()> {
    bounded(async {
        let host = Host::start().await?;
        let gateway = host.gateway(|_| ()).await?;
        let alice = host.member("Alice").await?;
        let bob = host.member("Bob").await?;

        // Bob's browser watches the mic, the game audio, the camera and a native mic.
        let mut viewer = browser(&gateway, &bob, &[
            (Direction::Watch, Kind::Audio, 1),
            (Direction::Watch, Kind::Audio, 2),
            (Direction::Watch, Kind::Video, 3),
            (Direction::Watch, Kind::Audio, 4),
        ]).await?;
        // Alice's browser publishes the mic, game audio and camera.
        let mut publisher = browser_with_metadata(&gateway, &alice, &[
            (Direction::Publish, Kind::Audio, 1),
            (Direction::Publish, Kind::Audio, 2),
            (Direction::Publish, Kind::Video, 3),
        ], None, &[(1, rtc::AudioSource::Microphone), (2, rtc::AudioSource::Game{video_track:3})], &[]).await?;
        let catalog: noise_relay::client::playback::PlaybackCatalog = serde_json::from_value(
            call(&host.owner, Some(&bob), "presence", json!({"channel": CHANNEL})).await?
        )?;
        assert_eq!(catalog.watch_tracks(&[3], &[1], Some(3))?, [1,2,3]);
        assert_eq!(gateway.sessions(), 2);
        // A native watcher sees exactly the wire contract.
        let native_watch = host.native(&host.owner_session, json!({"kind":"watch","tracks":[1,2,3]})).await?;
        // A native publisher speaks into track 4.
        let native_mic = host.native(&host.owner_session, json!({"kind":"audio","track":4,"codec":"opus"})).await?;
        viewer.wait_connected().await?;
        publisher.wait_connected().await?;

        let (mic, game, camera) = (publisher.mids[0], publisher.mids[1], publisher.mids[2]);
        let feeder = {
            let write = publisher.write.clone();
            let native_mic = native_mic.clone();
            tokio::spawn(async move {
                for n in 0..150u16 {
                    let _ = write.send((mic, opus(0xa1, n)));
                    let _ = write.send((game, opus(0xb2, n)));
                    if n % 2 == 0 {
                        let _ = write.send((camera, vp8(n, n % 30 == 0)));
                    }
                    let packet = media::encode_audio(4, u32::from(n) * 960, &opus(0xc4, n)).unwrap();
                    let _ = native_mic.send_datagram(packet);
                    sleep(Duration::from_millis(20)).await;
                }
            })
        };

        // Native side: decode datagrams and frame streams from the relay.
        let native_seen = tokio::spawn(async move {
            let mut audio: HashMap<u8, usize> = HashMap::new();
            let mut video = Vec::new();
            let deadline = tokio::time::Instant::now() + WAIT;
            while (audio.get(&1).copied().unwrap_or(0) < 20 || audio.get(&2).copied().unwrap_or(0) < 20 || video.len() < 5)
                && tokio::time::Instant::now() < deadline
            {
                tokio::select! {
                    Ok(raw) = native_watch.read_datagram() => {
                        let unit = media::decode(raw).unwrap();
                        assert_eq!(unit.kind, Kind::Audio);
                        let tag = if unit.track == 1 { 0xa1 } else { 0xb2 };
                        assert_eq!(unit.payload[..2], [0xfc, tag]);
                        *audio.entry(unit.track).or_default() += 1;
                    }
                    Ok(mut stream) = native_watch.accept_uni() => {
                        let raw = stream.read_to_end(frame::MAX_FRAME).await.unwrap();
                        let unit = media::decode(Bytes::from(raw)).unwrap();
                        assert_eq!((unit.track, unit.kind), (3, Kind::Video));
                        let n = u16::from_be_bytes([unit.payload[unit.payload.len() - 3002], unit.payload[unit.payload.len() - 3001]]);
                        assert_eq!(&unit.payload[..], &vp8(n, unit.keyframe)[..]);
                        video.push((n, unit.keyframe));
                    }
                    _ = sleep(Duration::from_millis(100)) => {}
                }
            }
            (audio, video, native_watch)
        });

        let [w_mic, w_game, w_camera, w_native] = [viewer.mids[0], viewer.mids[1], viewer.mids[2], viewer.mids[3]];
        let seen = collect(&mut viewer, |s| {
            [w_mic, w_game, w_native].iter().all(|m| s.get(m).is_some_and(|v| v.len() >= 20))
                && s.get(&w_camera).is_some_and(|v| v.len() >= 5)
        }).await;
        for (mid, tag) in [(w_mic, 0xa1), (w_game, 0xb2), (w_native, 0xc4)] {
            let packets = seen.get(&mid).with_context(|| format!("no audio for tag {tag:#x}"))?;
            ensure!(packets.len() >= 20, "only {} packets for {tag:#x}", packets.len());
            for packet in packets {
                let n = u16::from_be_bytes([packet[2], packet[3]]);
                ensure!(packet == &opus(tag, n), "audio payload changed in transit");
            }
        }
        let frames = seen.get(&w_camera).context("no video")?;
        ensure!(frames.len() >= 5, "only {} video frames", frames.len());
        for f in frames {
            let n = u16::from_be_bytes([f[f.len() - 3002], f[f.len() - 3001]]);
            ensure!(f == &vp8(n, media::vp8_is_keyframe(f)), "video frame changed in transit");
        }
        // The first frame a fresh viewer decodes is a key frame.
        ensure!(media::vp8_is_keyframe(&frames[0]), "viewer did not start at a key frame");

        let (audio, video, native_watch) = native_seen.await?;
        ensure!(audio.get(&1).copied().unwrap_or(0) >= 20 && audio.get(&2).copied().unwrap_or(0) >= 20,
            "native watcher audio {audio:?}");
        ensure!(video.len() >= 5, "native watcher video {video:?}");
        feeder.abort();
        native_watch.close(0u8.into(), b"done");
        native_mic.close(0u8.into(), b"done");
        drop(viewer);
        drop(publisher);
        host.endpoint.close(0u8.into(), b"done");
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pinned_browser_watch_ends_when_a_selected_track_is_reused() -> Result<()> {
    bounded(async {
        let host = Host::start().await?;
        let gateway = host.gateway(|_| ()).await?;
        let session = &host.owner_session;
        let mic = |track: u8| json!({"kind":"audio","track":track,"codec":"opus"});
        let _first = host.native(session, mic(10)).await?;
        let second = host.native(session, mic(11)).await?;
        let catalog = call(&host.owner, Some(session), "presence", json!({"channel":CHANNEL})).await?;
        let generation = |track: u8| -> Result<u64> {
            catalog["tracks"].as_array().context("missing tracks")?.iter()
                .find(|t| t["track"] == track)
                .and_then(|t| t["generation"].as_u64()).context("missing generation")
        };
        let entries = [(Direction::Watch, Kind::Audio, 10), (Direction::Watch, Kind::Audio, 11)];
        let pins = [(10, generation(10)?), (11, generation(11)?)];
        let watch = |pins| browser_with_metadata(&gateway, session, &entries, None, &[], pins);
        let mut viewer = watch(&pins).await?;
        viewer.wait_connected().await?;
        for n in 0..10u16 {
            second.send_datagram(media::encode_audio(11, u32::from(n) * 960, &opus(0x11, n))?)?;
            sleep(Duration::from_millis(20)).await;
        }
        let (mid, packet) = timeout(WAIT, viewer.received.recv()).await?.context("no original audio")?;
        assert_eq!(mid, viewer.mids[1]);
        assert_eq!(packet[1], 0x11);

        second.close(0u8.into(), b"publisher left");
        timeout(WAIT, viewer.closed.wait_for(|closed| *closed)).await.context("stale browser still connected")??;
        let replacement = host.native(session, mic(11)).await?;
        let denied = watch(&pins).await.err().context("stale generation admitted")?;
        assert!(matches!(denied.downcast_ref::<rtc::Error>(), Some(rtc::Error::Denied(code)) if code == "invalid_input:source_unavailable"));

        let witness = host.native(session, json!({"kind":"watch","tracks":[11]})).await?;
        for n in 10..20u16 {
            replacement.send_datagram(media::encode_audio(11, u32::from(n) * 960, &opus(0x22, n))?)?;
            sleep(Duration::from_millis(20)).await;
        }
        let received = media::decode(timeout(WAIT, witness.read_datagram()).await??)?;
        assert_eq!(received.payload[1], 0x22);
        while let Ok((_, packet)) = viewer.received.try_recv() {
            assert_ne!(packet[1], 0x22, "replacement reached the old browser");
        }
        Ok(())
    }).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn permission_loss_tears_down_browser_session() -> Result<()> {
    bounded(async {
        let host = Host::start().await?;
        let gateway = host.gateway(|_| ()).await?;
        let guest = host.member("Guest").await?;
        let mut publisher = browser(&gateway, &guest, &[
            (Direction::Publish, Kind::Audio, 7),
            (Direction::Watch, Kind::Video, 8),
        ]).await?;
        publisher.wait_connected().await?;
        let watcher = host.native(&host.owner_session, json!({"kind":"watch","tracks":[7]})).await?;
        let mid = publisher.mids[0];
        let write = publisher.write.clone();
        let feeder = tokio::spawn(async move {
            for n in 0.. {
                if write.send((mid, opus(0x77, n))).is_err() { break }
                sleep(Duration::from_millis(20)).await;
            }
        });
        timeout(WAIT, watcher.read_datagram()).await.context("no media before revocation")??;

        // Signing out revokes the session; the host closes the native joins.
        call(&host.owner, Some(&guest), "account", json!({"op":"sign_out"})).await?;
        let deadline = tokio::time::Instant::now() + WAIT;
        while gateway.sessions() != 0 {
            ensure!(tokio::time::Instant::now() < deadline, "browser session outlived its permission");
            sleep(Duration::from_millis(20)).await;
        }
        // The browser is told at once (DTLS close_notify), not left to time out.
        timeout(Duration::from_secs(2), publisher.closed.wait_for(|c| *c))
            .await
            .context("browser not told about the teardown")??;
        // Media stops: drain anything in flight, then expect silence.
        sleep(Duration::from_millis(200)).await;
        while timeout(Duration::from_millis(10), watcher.read_datagram()).await.is_ok() {}
        ensure!(timeout(Duration::from_millis(500), watcher.read_datagram()).await.is_err(),
            "media still flowing after revocation");
        // The revoked session cannot reconnect.
        let again = browser(&gateway, &guest, &[(Direction::Publish, Kind::Audio, 7)]).await;
        let error = again.err().context("revoked session admitted")?;
        ensure!(matches!(error.downcast_ref::<rtc::Error>(), Some(rtc::Error::Denied(code)) if code == "unauthenticated"),
            "unexpected error {error:#}");
        feeder.abort();
        host.endpoint.close(0u8.into(), b"done");
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offers_are_validated_and_limited() -> Result<()> {
    bounded(async {
        let host = Host::start().await?;
        let gateway = host
            .gateway(|c| {
                c.max_sessions = 1;
                c.idle_timeout = Duration::from_secs(2);
                c.connect_timeout = Duration::from_secs(2);
            })
            .await?;
        let member = host.member("Member").await?;
        let code = |r: Result<Browser>| {
            r.err()
                .and_then(|e| e.downcast_ref::<rtc::Error>().cloned())
        };

        // Unknown session: the host's own denial is reported.
        let denied = browser(
            &gateway,
            "not-a-session",
            &[(Direction::Watch, Kind::Audio, 1)],
        )
        .await;
        ensure!(matches!(code(denied), Some(rtc::Error::Denied(c)) if c == "unauthenticated"));
        // A map that disagrees with the SDP is refused before any native join.
        let mut peer = str0m_config().build(Instant::now());
        let mut api = peer.sdp_api();
        let mid = api.add_media(MediaKind::Audio, Flow::SendOnly, None, None, None);
        let (offer, _) = api.apply().unwrap();
        for (direction, kind, sdp) in [
            (Direction::Watch, Kind::Audio, offer.to_sdp_string()),
            (Direction::Publish, Kind::Video, offer.to_sdp_string()),
            (
                Direction::Publish,
                Kind::Audio,
                offer.to_sdp_string().replace("a=sendonly", "a=sendrecv"),
            ),
            (Direction::Publish, Kind::Audio, "v=0\r\nnonsense".into()),
        ] {
            let result = gateway
                .answer(rtc::Offer {
                    session: member.clone(),
                    member_id: None,
                    video_target_kbps: None,
                    watch_video_kbps: None,
                    channel: CHANNEL,
                    sdp,
                    tracks: vec![TrackMap {
                        generation: None,
                        audio_source: None,
                        mid: mid.to_string(),
                        track: 1,
                        direction,
                        kind,
                        codec: None,
                    }],
                })
                .await;
            ensure!(matches!(
                result
                    .err()
                    .and_then(|e| e.downcast_ref::<rtc::Error>().cloned()),
                Some(rtc::Error::InvalidOffer)
            ));
        }
        // An audio m-line without Opus is unsupported.
        let mut peer = str0m::RtcConfig::new()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .clear_codecs()
            .enable_pcmu(true, false)
            .build(Instant::now());
        let mut api = peer.sdp_api();
        let mid = api.add_media(MediaKind::Audio, Flow::SendOnly, None, None, None);
        let (offer, _) = api.apply().unwrap();
        let result = gateway
            .answer(rtc::Offer {
                session: member.clone(),
                member_id: None,
                video_target_kbps: None,
                watch_video_kbps: None,
                channel: CHANNEL,
                sdp: offer.to_sdp_string(),
                tracks: vec![TrackMap {
                    generation: None,
                    audio_source: None,
                    mid: mid.to_string(),
                    track: 1,
                    direction: Direction::Publish,
                    kind: Kind::Audio,
                    codec: None,
                }],
            })
            .await;
        let error = result
            .err()
            .and_then(|e| e.downcast_ref::<rtc::Error>().cloned());
        ensure!(
            matches!(
                error,
                Some(rtc::Error::UnsupportedCodec | rtc::Error::InvalidOffer)
            ),
            "{error:?}"
        );
        ensure!(gateway.sessions() == 0, "refused offers hold no session");

        // The session limit.
        let first = browser(&gateway, &member, &[(Direction::Watch, Kind::Audio, 1)]).await?;
        let busy = browser(&gateway, &member, &[(Direction::Watch, Kind::Audio, 2)]).await;
        ensure!(matches!(code(busy), Some(rtc::Error::ServerBusy)));
        // A browser that goes away is reaped by the idle limit, freeing its slot
        // and its native joins.
        drop(first);
        let deadline = tokio::time::Instant::now() + WAIT;
        while gateway.sessions() != 0 {
            ensure!(
                tokio::time::Instant::now() < deadline,
                "idle session not reaped"
            );
            sleep(Duration::from_millis(50)).await;
        }
        let mut next = browser(&gateway, &member, &[(Direction::Watch, Kind::Audio, 1)]).await?;
        next.wait_connected().await?;
        host.endpoint.close(0u8.into(), b"done");
        Ok(())
    })
    .await
}

/// Three simultaneous native publishers, each member watching both friends
/// over independent video-only browser transports alongside voice. Validate
/// routing and recovery with synthetic payload IDs, without opening devices.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn three_native_shares_six_browser_watches_and_voice_recover_after_a_gap() -> Result<()> {
    bounded(async {
        let host = Host::start_with(Some(60_000)).await?;
        let gateway = host.gateway(|_| ()).await?;
        let members = [host.member("One").await?, host.member("Two").await?, host.member("Three").await?];
        let mut sources = Vec::new();
        let mut watches = Vec::new();
        let mut voices = Vec::new();
        for (i, member) in members.iter().enumerate() {
            let track = 21 + i as u8;
            let video = host.native(member, json!({"kind":"video","track":track,"codec":"vp8"})).await?;
            let mic = host.native(member, json!({"kind":"audio","track":track-20,"codec":"opus"})).await?;
            // This harness binds the gateway separately from the native host.
            // A missing hint must leave the grant and keyframe channel intact.
            assert_eq!(noise_relay::control::viewer_hint(&video).await?, None);
            sources.push((track, video, mic));
        }
        for (i, member) in members.iter().enumerate() {
            let mut voice = Vec::new();
            for &(track, _, _) in &sources {
                if track == 21 + i as u8 { continue; }
                let mut watch = browser(&gateway, member, &[(Direction::Watch, Kind::Video, track)]).await?;
                watch.wait_connected().await?;
                watches.push((track, watch));
                voice.push((Direction::Watch, Kind::Audio, track - 20));
            }
            let mut audio = browser(&gateway, member, &voice).await?;
            audio.wait_connected().await?;
            voices.push((voice, audio));
        }
        for (_, video, _) in &sources {
            assert_eq!(noise_relay::control::video_target(video, 10_000).await?, 10_000);
        }
        for n in 0..45u16 {
            for (track, video, mic) in &sources {
                mic.send_datagram(media::encode_audio(track - 20, u32::from(n) * 960, &opus(*track, n))?)?;
                if n == 15 && *track == 21 { continue; }
                let key = n % 10 == 0;
                let bytes = vp8(u16::from(*track) * 100 + n, key);
                let unit = media::encode_video_codec(rtc::Codec::Vp8, *track, n as u8, u32::from(n) * 1800, key, &bytes)?;
                frame::send_video(video, unit, tokio::time::Instant::now() + WAIT).await?;
            }
            sleep(Duration::from_millis(20)).await;
        }
        sleep(Duration::from_millis(250)).await;
        assert_eq!(watches.len(), 6);
        for (track, mut watch) in watches {
            let mut before = 0;
            let mut after = 0;
            while let Ok((mid, data)) = watch.received.try_recv() {
                assert_eq!(mid, watch.mids[0]);
                let start = if media::vp8_is_keyframe(&data) { 10 } else { 3 };
                let id = u16::from_be_bytes(data[start..start+2].try_into()?);
                assert_eq!(id / 100, u16::from(track));
                let n = id % 100;
                assert!(!(track == 21 && (16..20).contains(&n)), "dependent frame after missing reference");
                before += usize::from(n < 15);
                after += usize::from(n >= 20);
            }
            ensure!(before >= 5 && after >= 10, "track {track}: {before} before gap, {after} after");
        }
        for (mapping, mut voice) in voices {
            let mut counts = [0; 2];
            while let Ok((mid, data)) = voice.received.try_recv() {
                let index = voice.mids.iter().position(|&id| id == mid).context("unknown audio mid")?;
                assert_eq!(data[1], mapping[index].2 + 20);
                counts[index] += 1;
            }
            ensure!(counts.iter().all(|n| *n >= 20), "voice packets {counts:?}");
        }
        host.endpoint.close(0u8.into(), b"done");
        Ok(())
    }).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn late_viewer_starts_at_requested_key_frame() -> Result<()> {
    bounded(async {
        let host = Host::start().await?;
        let gateway = host.gateway(|_| ()).await?;
        let alice = host.member("Alice").await?;
        let bob = host.member("Bob").await?;
        let mut publisher =
            browser(&gateway, &alice, &[(Direction::Publish, Kind::Video, 5)]).await?;
        publisher.wait_connected().await?;
        let camera = publisher.mids[0];
        // The camera sends a key frame only when asked, like an encoder that
        // honours PLI and otherwise sends deltas.
        let write = publisher.write.clone();
        let mut requests = std::mem::replace(
            &mut publisher.keyframe_requests,
            mpsc::unbounded_channel().1,
        );
        let feeder = tokio::spawn(async move {
            let mut keys = 0u32;
            for n in 0..400u16 {
                let mut key = false;
                while requests.try_recv().is_ok() {
                    key = true;
                }
                keys += u32::from(key);
                let _ = write.send((camera, vp8(n, key)));
                sleep(Duration::from_millis(25)).await;
            }
            keys
        });
        sleep(Duration::from_millis(300)).await;

        let mut viewer = browser(&gateway, &bob, &[(Direction::Watch, Kind::Video, 5)]).await?;
        viewer.wait_connected().await?;
        let mid = viewer.mids[0];
        let seen = collect(&mut viewer, |s| s.get(&mid).is_some_and(|v| v.len() >= 10)).await;
        let frames = seen.get(&mid).context("late viewer received no video")?;
        ensure!(frames.len() >= 10, "only {} frames", frames.len());
        ensure!(
            media::vp8_is_keyframe(&frames[0]),
            "late viewer did not start at a key frame"
        );
        feeder.abort();
        host.endpoint.close(0u8.into(), b"done");
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn browser_leave_releases_native_tracks_promptly() -> Result<()> {
    bounded(async {
        let host = Host::start().await?;
        // The default 30 s idle limit must not be what reclaims a clean leave.
        let gateway = host.gateway(|_| ()).await?;
        let member = host.member("Member").await?;
        let mut first = browser(
            &gateway,
            &member,
            &[
                (Direction::Publish, Kind::Audio, 9),
                (Direction::Publish, Kind::Video, 10),
                (Direction::Watch, Kind::Audio, 11),
            ],
        )
        .await?;
        first.wait_connected().await?;
        // While it is live, the tracks are taken.
        let busy = browser(
            &gateway,
            &host.owner_session,
            &[(Direction::Publish, Kind::Audio, 9)],
        )
        .await;
        ensure!(
            matches!(busy.err().and_then(|e| e.downcast_ref::<rtc::Error>().cloned()),
            Some(rtc::Error::Denied(code)) if code == "track_busy")
        );
        let left = Instant::now();
        first.close.notify_one();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while gateway.sessions() != 0 {
            ensure!(
                tokio::time::Instant::now() < deadline,
                "closed browser still holds its session"
            );
            sleep(Duration::from_millis(20)).await;
        }
        // The host frees the native tracks with the session.
        let mut second = loop {
            match browser(
                &gateway,
                &host.owner_session,
                &[
                    (Direction::Publish, Kind::Audio, 9),
                    (Direction::Publish, Kind::Video, 10),
                ],
            )
            .await
            {
                Ok(next) => break next,
                Err(e) if left.elapsed() < Duration::from_secs(3) => {
                    let _ = e;
                    sleep(Duration::from_millis(50)).await;
                }
                Err(e) => return Err(e.context("tracks not released after leave")),
            }
        };
        second.wait_connected().await?;
        host.endpoint.close(0u8.into(), b"done");
        Ok(())
    })
    .await
}

/// An AV1 temporal unit of OBUs with size fields: a sequence header on key
/// frames, then one frame OBU with an identifying body.
fn av1(n: u16, key: bool) -> Vec<u8> {
    let mut unit = Vec::new();
    if key {
        // Sequence header OBU (type 1).
        unit.extend_from_slice(&[
            0x0a, 0x0b, 0x00, 0x00, 0x00, 0x24, 0xc4, 0xff, 0xdf, 0x00, 0x68, 0x02, 0x10,
        ]);
    }
    let mut body = n.to_be_bytes().to_vec();
    body.extend((0..2500u32).map(|i| (i as u8) ^ (n as u8)));
    // Frame OBU (type 6) with a two-byte LEB128 size.
    unit.push(0x32);
    unit.push(0x80 | (body.len() & 0x7f) as u8);
    unit.push((body.len() >> 7) as u8);
    unit.extend_from_slice(&body);
    unit
}

/// (type, payload) of each OBU except temporal delimiters, so differences in
/// size fields introduced by packetization do not matter.
fn obus(mut data: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let mut out = Vec::new();
    while let Some(&header) = data.first() {
        let kind = (header >> 3) & 0x0f;
        let mut at = 1 + usize::from(header & 0x04 != 0);
        let size = if header & 0x02 != 0 {
            let mut size = 0usize;
            for shift in 0..8 {
                let byte = data[at];
                at += 1;
                size |= usize::from(byte & 0x7f) << (7 * shift);
                if byte & 0x80 == 0 {
                    break;
                }
            }
            size
        } else {
            data.len() - at
        };
        if kind != 2 {
            out.push((kind, data[at..at + size].to_vec()));
        }
        data = &data[at + size..];
    }
    out
}

/// The frame number carried in the last OBU of an `av1` unit.
fn av1_number(units: &[(u8, Vec<u8>)]) -> Option<u16> {
    let body = &units.last()?.1;
    Some(u16::from_be_bytes([*body.first()?, *body.get(1)?]))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn web_rtp_publishers_reach_generation_pinned_native_video_in_all_codecs() -> Result<()> {
    use noise_relay::client::{
        Login,
        playback::{NativeVideoReceiver, PlaybackCatalog},
    };
    bounded(async {
        let host = Host::start().await?;
        let gateway = host.gateway(|_| ()).await?;
        let login = Login {
            pin: noise_relay::invite::format_pin(&identity::fingerprint(&host.dir.join("client"))?),
            session: host.member("Viewer").await?,
            address: host.addr.to_string(),
            invite_hash: String::new(),
            transport: transport::NativeTransport::Udp,
        };
        let mut errors = Vec::new();
        for (i, codec) in [rtc::Codec::H264, rtc::Codec::H265, rtc::Codec::Vp9, rtc::Codec::Vp8, rtc::Codec::Av1].into_iter().enumerate() {
            let session = host.member(&format!("Sender {i}")).await?;
            let track = 21 + i as u8;
            let mut cfg = str0m_config().clear_codecs();
            let key: &[u8] = match codec {
                rtc::Codec::H264 | rtc::Codec::H265 => {
                    let (data, delimiter): (&[u8], u8) = if codec == rtc::Codec::H264 {
                        cfg.codec_config().add_h264(114.into(),Some(115.into()),true,0x640034);
                        (include_bytes!("../src/native_video/decoder/codecs/h264-320x180.h264"), 9)
                    } else {
                        cfg = cfg.enable_h265(true);
                        (include_bytes!("../src/native_video/decoder/codecs/h265-320x180.h265"), 0x46)
                    };
                    let end = data.windows(5).skip(1).position(|w| w == [0,0,0,1,delimiter]).context("second picture")? + 1;
                    &data[..end]
                }
                _ => {
                    let ivf: &[u8] = match codec {
                        rtc::Codec::Vp8 => {
                            cfg = cfg.enable_vp8(true);
                            include_bytes!("../src/native_video/decoder/vp8.ivf")
                        }
                        rtc::Codec::Vp9 => {
                            cfg = cfg.enable_vp9(true);
                            include_bytes!("../src/native_video/decoder/codecs/vp9-320x180.ivf")
                        }
                        _ => {
                            cfg = cfg.enable_av1(true);
                            include_bytes!("../src/rendition/probe.ivf")
                        }
                    };
                    &ivf[44..44 + u32::from_le_bytes(ivf[32..36].try_into()?) as usize]
                }
            };
            let (mut peer,_) = browser_with_config(&gateway,&session,
                &[(Direction::Publish,Kind::Video,track)],Some(codec),&[],cfg).await?;
            peer.wait_connected().await?;
            let selected = PlaybackCatalog::fetch(&login,CHANNEL).await?.video_publication(track)?;
            let watch = NativeVideoReceiver::watch_publication(&login,CHANNEL,selected);
            let feed = async {
                loop {
                    let _ = peer.write.send((peer.mids[0],key.to_vec()));
                    sleep(Duration::from_millis(100)).await;
                }
            };
            let result = tokio::select! {
                biased;
                result = timeout(WAIT,watch) => result?,
                _ = feed => unreachable!(),
            };
            match result {
                Ok(mut video) => {
                    assert_eq!(video.codec,codec);
                    assert_eq!(video.size(),(320,180));
                    assert!(timeout(WAIT,video.next_unit()).await??.keyframe);
                }
                Err(error) => errors.push(format!("{codec:?}: {error:#}")),
            }
            peer.close.notify_one();
        }
        ensure!(errors.is_empty(), "{}",errors.join(", "));
        Ok(())
    }).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn av1_flows_between_browsers_and_native_relay() -> Result<()> {
    bounded(async {
        let host = Host::start().await?;
        let gateway = host.gateway(|_| ()).await?;
        let alice = host.member("Alice").await?;
        let bob = host.member("Bob").await?;
        let av1_codec = Some(rtc::Codec::Av1);
        let mut viewer = browser_with(
            &gateway,
            &bob,
            &[
                (Direction::Watch, Kind::Video, 20),
                (Direction::Watch, Kind::Video, 21),
            ],
            av1_codec,
        )
        .await?;
        let mut publisher = browser_with(
            &gateway,
            &alice,
            &[(Direction::Publish, Kind::Video, 20)],
            av1_codec,
        )
        .await?;
        let native_watch = host
            .native(&host.owner_session, json!({"kind":"watch","tracks":[20]}))
            .await?;
        let native_camera = host
            .native(
                &host.owner_session,
                json!({"kind":"video","track":21,"codec":"av1"}),
            )
            .await?;
        viewer.wait_connected().await?;
        publisher.wait_connected().await?;
        let camera = publisher.mids[0];
        let write = publisher.write.clone();
        let feeder = {
            let native_camera = native_camera.clone();
            tokio::spawn(async move {
                for n in 0..150u16 {
                    let key = n % 15 == 0;
                    let _ = write.send((camera, av1(n, key)));
                    let unit =
                        media::encode_av1(21, n as u8, u32::from(n) * 3000, key, &av1(n, key))
                            .unwrap();
                    let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
                    let _ = frame::send(&native_camera, unit, deadline).await;
                    sleep(Duration::from_millis(33)).await;
                }
            })
        };

        // Native watcher: AV1 units from the browser keep their OBUs.
        let mut native_frames = Vec::new();
        let deadline = tokio::time::Instant::now() + WAIT;
        while native_frames.len() < 5 {
            let mut stream = tokio::time::timeout_at(deadline, native_watch.accept_uni())
                .await
                .context("no native AV1")??;
            let raw = stream.read_to_end(frame::MAX_FRAME).await?;
            let unit = media::decode(Bytes::from(raw))?;
            ensure!(unit.codec == rtc::Codec::Av1 && unit.track == 20);
            native_frames.push(unit);
        }
        for unit in &native_frames {
            let units = obus(&unit.payload);
            let n = av1_number(&units).context("empty AV1 unit")?;
            ensure!(
                units == obus(&av1(n, units.len() == 2)),
                "AV1 changed in transit"
            );
            ensure!(
                unit.keyframe == (units.len() == 2),
                "key frame flag mismatch"
            );
        }

        // Browser viewer: the browser's and the native AV1 camera both arrive.
        let (from_browser, from_native) = (viewer.mids[0], viewer.mids[1]);
        let seen = collect(&mut viewer, |s| {
            [from_browser, from_native]
                .iter()
                .all(|m| s.get(m).is_some_and(|v| v.len() >= 5))
        })
        .await;
        for mid in [from_browser, from_native] {
            let frames = seen.get(&mid).context("viewer missing an AV1 track")?;
            ensure!(frames.len() >= 5, "only {} AV1 frames", frames.len());
            ensure!(
                obus(&frames[0]).first().is_some_and(|o| o.0 == 1),
                "viewer did not start at a sequence header"
            );
            for f in frames {
                let units = obus(f);
                let n = av1_number(&units).context("empty AV1 frame")?;
                ensure!(
                    units == obus(&av1(n, units.len() == 2)),
                    "AV1 changed in transit"
                );
            }
        }

        // A VP8 m-line never receives an AV1 publisher's units.
        let mut vp8_viewer =
            browser(&gateway, &bob, &[(Direction::Watch, Kind::Video, 21)]).await?;
        vp8_viewer.wait_connected().await?;
        let deliveries = timeout(Duration::from_secs(1), vp8_viewer.received.recv()).await;
        ensure!(deliveries.is_err(), "AV1 forwarded into a VP8 m-line");

        // A session that publishes AV1 cannot also negotiate VP8 video.
        let mixed = gateway
            .answer(rtc::Offer {
                session: alice.clone(),
                member_id: None,
                video_target_kbps: None,
                watch_video_kbps: None,
                channel: CHANNEL,
                sdp: String::new(),
                tracks: vec![
                    TrackMap {
                        generation: None,
                        audio_source: None,
                        mid: "a".into(),
                        track: 30,
                        direction: Direction::Publish,
                        kind: Kind::Video,
                        codec: av1_codec,
                    },
                    TrackMap {
                        generation: None,
                        audio_source: None,
                        mid: "b".into(),
                        track: 31,
                        direction: Direction::Watch,
                        kind: Kind::Video,
                        codec: None,
                    },
                ],
            })
            .await;
        ensure!(matches!(
            mixed
                .err()
                .and_then(|e| e.downcast_ref::<rtc::Error>().cloned()),
            Some(rtc::Error::UnsupportedCodec | rtc::Error::InvalidOffer)
        ));
        // An audio map that names a video codec is invalid.
        let wrong = TrackMap {
            generation: None,
            audio_source: None,
            mid: "a".into(),
            track: 1,
            direction: Direction::Publish,
            kind: Kind::Audio,
            codec: av1_codec,
        };
        ensure!(wrong.checked_codec().is_none());
        feeder.abort();
        host.endpoint.close(0u8.into(), b"done");
        Ok(())
    })
    .await
}

/// Keep a publisher's camera sending, so the gateway knows its SSRC.
fn feed_camera(browser: &Browser) -> JoinHandle<()> {
    let (write, camera) = (browser.write.clone(), browser.mids[0]);
    tokio::spawn(async move {
        for n in 0.. {
            if write.send((camera, vp8(n, n % 30 == 0))).is_err() {
                break;
            }
            sleep(Duration::from_millis(33)).await;
        }
    })
}

async fn expect_remb(browser: &mut Browser, kbps: u64) -> Result<()> {
    let mut remb = browser.remb.clone();
    let reached = timeout(WAIT, remb.wait_for(|r| *r == Some(kbps))).await;
    ensure!(
        matches!(reached, Ok(Ok(_))),
        "REMB never became {kbps} kbps, last {:?}",
        *browser.remb.borrow()
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn browser_video_rate_follows_the_host_budget() -> Result<()> {
    bounded(async {
        // One viewer gets the full video allocation, and two viewers split it.
        let host = Host::start_with(Some(20_000)).await?;
        let gateway = host.gateway(|c| c.video_budget_kbps = Some(20_000)).await?;
        let alice = host.member("Alice").await?;
        let bob = host.member("Bob").await?;
        let mut publisher = browser(
            &gateway,
            &alice,
            &[
                (Direction::Publish, Kind::Video, 40),
                (Direction::Publish, Kind::Audio, 41),
            ],
        )
        .await?;
        publisher.wait_connected().await?;
        let feeder = feed_camera(&publisher);

        // Nobody watches: keep the startup rate within the host's budget.
        expect_remb(&mut publisher, 8_000 + 128).await?;
        // One viewer: the host grants the full request.
        let first = host
            .native(&host.owner_session, json!({"kind":"watch","tracks":[40]}))
            .await?;
        expect_remb(&mut publisher, 20_000 + 128).await?;
        // A second viewer halves the budget per copy.
        let second = host
            .native(&bob, json!({"kind":"watch","tracks":[40]}))
            .await?;
        expect_remb(&mut publisher, 10_000 + 128).await?;
        // The viewer leaves and the rate is restored.
        second.close(0u8.into(), b"leaving");
        expect_remb(&mut publisher, 20_000 + 128).await?;
        // The last viewer leaves, so the browser returns to its startup rate.
        first.close(0u8.into(), b"leaving");
        expect_remb(&mut publisher, 8_000 + 128).await?;
        feeder.abort();
        host.endpoint.close(0u8.into(), b"done");
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn browser_video_is_not_capped_without_a_budget() -> Result<()> {
    bounded(async {
        let host = Host::start().await?;
        let gateway = host.gateway(|_| ()).await?;
        let alice = host.member("Alice").await?;
        let bob = host.member("Bob").await?;
        let mut publisher =
            browser(&gateway, &alice, &[(Direction::Publish, Kind::Video, 42)]).await?;
        publisher.wait_connected().await?;
        let feeder = feed_camera(&publisher);
        let _first = host
            .native(&host.owner_session, json!({"kind":"watch","tracks":[42]}))
            .await?;
        let _second = host
            .native(&bob, json!({"kind":"watch","tracks":[42]}))
            .await?;
        // Several polling rounds pass without any REMB.
        sleep(Duration::from_secs(2)).await;
        ensure!(publisher.remb.borrow().is_none(), "capped without a budget");
        feeder.abort();
        host.endpoint.close(0u8.into(), b"done");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_gateway_answers_a_reachability_probe_only_on_its_own_proof() -> Result<()> {
    bounded(async {
        let host = Host::start().await?;
        let tokens = Arc::new(noise_relay::health::ProbeTokens::default());
        let probes = tokens.clone();
        let gateway = host.gateway(move |config| config.probes = Some(probes)).await?;
        let addr = gateway.local_addr();
        let token = tokens.issue(1)?;
        // No native leg: the WebRTC leg passes on its own proof of the token.
        noise_relay::health::probe::webrtc(addr, &token).await?;
        assert_eq!(tokens.peek(1).webrtc, Some("inside"));
        assert_eq!(tokens.peek(1).native, None);
        // An unknown token, or the token itself in clear, gets nothing back.
        assert!(noise_relay::health::probe::webrtc(addr, &[7; 16]).await.is_err());
        let socket = UdpSocket::bind("127.0.0.1:0").await?;
        let mut clear = noise_relay::health::PROBE_MAGIC.to_vec();
        clear.extend_from_slice(&token);
        clear.resize(noise_relay::health::PROBE_LEN, 0);
        socket.send_to(&clear, addr).await?;
        let mut buf = [0u8; 128];
        assert!(timeout(Duration::from_millis(500), socket.recv_from(&mut buf)).await.is_err());
        Ok(())
    })
    .await
}

/// Build a browser peer with a custom `str0m::RtcConfig` (e.g. non-default AV1
/// `level-idx` / `profile` / dual-profile Chrome offers) and connect it to the
/// gateway.
async fn browser_with_config(
    gateway: &rtc::Gateway,
    session: &str,
    entries: &[(Direction, Kind, u8)],
    video_codec: Option<rtc::Codec>,
    pins: &[(u8, u64)],
    config: str0m::RtcConfig,
) -> Result<(Browser, String)> {
    connect_browser(gateway, session, entries, video_codec, &[], pins, config).await
}

/// The shared peer builder: offer from `entries`, answer from the gateway,
/// then drive the peer in `run_browser`. Returns the browser and the answer SDP.
async fn connect_browser(
    gateway: &rtc::Gateway,
    session: &str,
    entries: &[(Direction, Kind, u8)],
    video_codec: Option<rtc::Codec>,
    audio_sources: &[(u8, rtc::AudioSource)],
    pins: &[(u8, u64)],
    config: str0m::RtcConfig,
) -> Result<(Browser, String)> {
    let mut peer = config.build(Instant::now());
    let socket = UdpSocket::bind("127.0.0.1:0").await?;
    let local = socket.local_addr()?;
    peer.add_local_candidate(Candidate::host(local, "udp")?);
    let mut api = peer.sdp_api();
    let mut mids = Vec::new();
    let mut tracks = Vec::new();
    for (direction, kind, track) in entries {
        let flow = match direction {
            Direction::Publish => Flow::SendOnly,
            Direction::Watch => Flow::RecvOnly,
        };
        let media_kind = match kind {
            Kind::Audio => MediaKind::Audio,
            Kind::Video => MediaKind::Video,
        };
        let mid = api.add_media(media_kind, flow, None, None, None);
        mids.push(mid);
        tracks.push(TrackMap {
            generation: pins
                .iter()
                .find(|(id, _)| id == track)
                .map(|(_, generation)| *generation),
            audio_source: audio_sources
                .iter()
                .find(|(id, _)| id == track)
                .map(|(_, source)| *source),
            mid: mid.to_string(),
            track: *track,
            direction: *direction,
            kind: *kind,
            codec: if *kind == Kind::Video {
                video_codec
            } else {
                None
            },
        });
    }
    let (offer, pending) = api.apply().context("offer")?;
    let answer = gateway
        .answer(rtc::Offer {
            session: session.to_owned(),
            member_id: None,
            video_target_kbps: None,
            watch_video_kbps: None,
            channel: CHANNEL,
            sdp: offer.to_sdp_string(),
            tracks,
        })
        .await?;
    peer.sdp_api()
        .accept_answer(pending, SdpAnswer::from_sdp_string(&answer.sdp)?)?;
    let (write, writes) = mpsc::unbounded_channel();
    let (deliver, received) = mpsc::unbounded_channel();
    let (connected_tx, connected) = watch::channel(false);
    let (requests, keyframe_requests) = mpsc::unbounded_channel();
    let (closed_tx, closed) = watch::channel(false);
    let (remb_tx, remb) = watch::channel(None);
    let close = Arc::new(tokio::sync::Notify::new());
    let task = tokio::spawn(run_browser(
        peer,
        socket,
        writes,
        deliver,
        connected_tx,
        requests,
        closed_tx,
        close.clone(),
        remb_tx,
    ));
    Ok((
        Browser {
            mids,
            write,
            received,
            connected,
            closed,
            close,
            keyframe_requests,
            remb,
            task,
        },
        answer.sdp,
    ))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_av1_publication_is_watchable_across_browser_av1_profiles_and_obu_orders() -> Result<()> {
    use noise_relay::{
        client::{
            Login,
            publish::{Av1Publisher, VideoColor, VideoFormat},
        },
        control, invite,
        transport::NativeTransport,
    };
    use str0m::{format::FormatParams, media::Frequency};

    bounded(async {
        let host = Host::start_with(Some(25_000)).await?;
        let gateway = host.gateway(|c| c.video_budget_kbps = Some(25_000)).await?;
        let sharer = host.member("WinApp").await?;
        let watcher = host.member("Browser").await?;

        // Native Windows-style AV1 publisher joins via `Av1Publisher::join_with_lane`
        // with explicit format and starts paused until a viewer wakes it.
        let pin = invite::format_pin(&identity::fingerprint(&host.dir.join("client"))?);
        let login = Login {
            pin,
            session: sharer.clone(),
            address: host.addr.to_string(),
            invite_hash: String::new(),
            transport: NativeTransport::Udp,
        };
        let pub_av1 = Av1Publisher::join_with_lane(
            &login,
            CHANNEL,
            21,
            VideoFormat {
                width: 2560,
                height: 1440,
                fps: 60,
                color: VideoColor::Sdr,
            },
            true,
            None,
        )
        .await?;
        let publication = pub_av1.publication().context("missing format_generation")?;
        assert_eq!(publication.track, 21);

        // Before any viewer watches, grant is 0.
        let initial_grant = control::video_target(&pub_av1.connection, 12_000).await?;
        assert_eq!(initial_grant, 0, "expected 0 grant before any viewer");

        // Presence advertises track 21 with codec "av1", format, and generation.
        let presence = call(&host.owner, Some(&watcher), "presence", json!({"channel": CHANNEL})).await?;
        let track_entry = presence["tracks"]
            .as_array()
            .context("presence tracks")?
            .iter()
            .find(|t| t["track"] == 21)
            .context("native AV1 track missing from presence")?;
        assert_eq!(track_entry["codec"], "av1");
        assert_eq!(track_entry["generation"], publication.generation);
        assert_eq!(track_entry["format"]["width"], 2560);
        assert_eq!(track_entry["format"]["height"], 1440);

        // Spawn native publisher loop: waits for positive grant / keyframe updates
        // and sends NVENC-style AV1 units (including TD-prefixed, metadata-first
        // HDR-style keyframes, and keyframes omitting the sequence header).
        let pub_conn = pub_av1.connection.clone();
        let pub_awake = Arc::new(tokio::sync::Notify::new());
        let wake_signal = pub_awake.clone();
        let publisher_task = tokio::spawn(async move {
            let mut applied_kbps = 0u32;
            let mut seq = 0u8;
            let mut n = 0u16;
            loop {
                if applied_kbps == 0 {
                    let Ok((_key, kbps)) =
                        control::next_video_update(&pub_conn, 12_000, applied_kbps).await
                    else {
                        break;
                    };
                    applied_kbps = kbps;
                    if applied_kbps > 0 {
                        wake_signal.notify_one();
                    }
                    continue;
                }
                // Drain non-blocking grant/keyframe updates.
                let mut force_key = n.is_multiple_of(10);
                if let Ok(Ok((key, kbps))) = timeout(
                    Duration::from_millis(1),
                    control::next_video_update(&pub_conn, 12_000, applied_kbps),
                )
                .await
                {
                    applied_kbps = kbps;
                    if applied_kbps == 0 {
                        continue;
                    }
                    if key {
                        force_key = true;
                    }
                }
                let raw = av1(n, force_key);
                let payload = if force_key && n.is_multiple_of(20) {
                    // Metadata OBU before Sequence Header (HDR style) + leading TD OBU.
                    let mut u = vec![0x12, 0x00, 0x2a, 0x03, 0x01, 0x02, 0x03];
                    u.extend_from_slice(&raw);
                    u
                } else if force_key {
                    // Leading Temporal Delimiter OBU (NVENC style).
                    let mut u = vec![0x12, 0x00];
                    u.extend_from_slice(&raw);
                    u
                } else {
                    let mut u = vec![0x12, 0x00];
                    u.extend_from_slice(&raw);
                    u
                };
                let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
                let _ = pub_av1
                    .send_frame(seq, u32::from(n) * 1500, force_key, &payload, deadline)
                    .await;
                seq = seq.wrapping_add(1);
                n = n.wrapping_add(1);
                sleep(Duration::from_millis(20)).await;
            }
        });

        // Case 1: Chrome-style dual-profile AV1 offer (PT 45 profile=0 + PT 47 profile=1).
        let mut chrome_cfg = str0m_config().clear_codecs();
        chrome_cfg.codec_config().add_config(
            45.into(),
            Some(46.into()),
            Codec::Av1,
            Frequency::NINETY_KHZ,
            None,
            FormatParams {
                profile: Some(0),
                level_idx: Some(5),
                tier: Some(0),
                ..Default::default()
            },
        );
        chrome_cfg.codec_config().add_config(
            47.into(),
            Some(48.into()),
            Codec::Av1,
            Frequency::NINETY_KHZ,
            None,
            FormatParams {
                profile: Some(1),
                level_idx: Some(5),
                tier: Some(0),
                ..Default::default()
            },
        );
        let (mut chrome_viewer, chrome_answer) = browser_with_config(
            &gateway,
            &watcher,
            &[(Direction::Watch, Kind::Video, 21)],
            Some(rtc::Codec::Av1),
            &[(21, publication.generation)],
            chrome_cfg,
        )
        .await?;
        assert!(
            chrome_answer.contains("a=rtpmap:45 AV1/90000"),
            "expected Chrome answer to pick profile=0 PT 45:\n{chrome_answer}"
        );
        chrome_viewer.wait_connected().await?;
        timeout(WAIT, pub_awake.notified())
            .await
            .context("native AV1 publisher never woke for browser viewer")?;
        let mid = chrome_viewer.mids[0];
        let seen = collect(&mut chrome_viewer, |s| {
            s.get(&mid).is_some_and(|v| v.len() >= 4)
        })
        .await;
        let frames = seen.get(&mid).context("Chrome viewer received no AV1 frames")?;
        ensure!(frames.len() >= 4, "only {} AV1 frames", frames.len());
        ensure!(
            obus(&frames[0]).first().is_some_and(|o| o.0 == 1),
            "first Chrome AV1 frame did not start with sequence header"
        );

        // Case 2: Non-default AV1 level-idx offer (Firefox / high-level decoder offering
        // only level-idx=8; previously rejected with `unsupported_codec`!).
        for (pt, rtx, profile, level_idx) in [(98u8, 99u8, 0u8, 8u8), (102, 103, 0, 12), (47, 48, 1, 5)] {
            let mut alt_cfg = str0m_config().clear_codecs();
            alt_cfg.codec_config().add_config(
                pt.into(),
                Some(rtx.into()),
                Codec::Av1,
                Frequency::NINETY_KHZ,
                None,
                FormatParams {
                    profile: Some(profile),
                    level_idx: Some(level_idx),
                    tier: Some(0),
                    ..Default::default()
                },
            );
            let (mut alt_viewer, alt_answer) = browser_with_config(
                &gateway,
                &watcher,
                &[(Direction::Watch, Kind::Video, 21)],
                Some(rtc::Codec::Av1),
                &[(21, publication.generation)],
                alt_cfg,
            )
            .await
            .with_context(|| format!("failed to negotiate AV1 profile={profile} level-idx={level_idx}"))?;
            assert!(
                alt_answer.contains(&format!("a=rtpmap:{pt} AV1/90000")),
                "answer did not negotiate offered AV1 PT {pt}:\n{alt_answer}"
            );
            alt_viewer.wait_connected().await?;
            let alt_mid = alt_viewer.mids[0];
            let alt_seen = collect(&mut alt_viewer, |s| {
                s.get(&alt_mid).is_some_and(|v| v.len() >= 3)
            })
            .await;
            let alt_frames = alt_seen
                .get(&alt_mid)
                .with_context(|| format!("no frames for profile={profile} level-idx={level_idx}"))?;
            ensure!(
                obus(&alt_frames[0]).first().is_some_and(|o| o.0 == 1),
                "profile={profile} level-idx={level_idx} did not start with sequence header"
            );
            alt_viewer.close.notify_one();
        }

        // Case 3: A browser offer with no AV1 codec cannot watch the native AV1 publication.
        let vp8_only = str0m_config().clear_codecs().enable_vp8(true);
        let refused = browser_with_config(
            &gateway,
            &watcher,
            &[(Direction::Watch, Kind::Video, 21)],
            Some(rtc::Codec::Av1),
            &[(21, publication.generation)],
            vp8_only,
        )
        .await;
        ensure!(
            matches!(
                refused
                    .err()
                    .and_then(|e| e.downcast_ref::<rtc::Error>().cloned()),
                Some(rtc::Error::UnsupportedCodec)
            ),
            "expected UnsupportedCodec for VP8-only browser watching AV1"
        );

        chrome_viewer.close.notify_one();
        publisher_task.abort();
        host.endpoint.close(0u8.into(), b"done");
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn per_member_pending_cap_evicts_oldest_unconnected_and_reaps_no_stun_fast() -> Result<()> {
    bounded(async {
        let host = Host::start().await?;
        let gateway = host
            .gateway(|c| {
                c.max_sessions = 16;
                c.max_pending_per_member = 2;
                c.connect_timeout = Duration::from_secs(15);
                c.initial_stun_timeout = Duration::from_secs(1);
            })
            .await?;
        let alice = host.member("Alice").await?;
        let bob = host.member("Bob").await?;

        let make_offer_sdp = || -> (String, String) {
            let mut peer = str0m_config().build(Instant::now());
            let mut api = peer.sdp_api();
            let mid = api.add_media(MediaKind::Audio, Flow::RecvOnly, None, None, None);
            let (offer, _) = api.apply().unwrap();
            (mid.to_string(), offer.to_sdp_string())
        };

        // Alice sends a burst of 6 unconnected offers (never sending STUN/DTLS).
        // Instead of refusing with ServerBusy, the gateway evicts Alice's oldest
        // unconnected session so all 6 offers succeed while Alice holds at most 2
        // pending slots and never drains the 16 global slots.
        for track in 1u8..=6 {
            let (mid, sdp) = make_offer_sdp();
            gateway
                .answer(rtc::Offer {
                    session: alice.clone(),
                    member_id: Some(100),
                    channel: CHANNEL,
                    sdp,
                    tracks: vec![TrackMap {
                        mid,
                        track,
                        generation: None,
                        direction: Direction::Watch,
                        kind: Kind::Audio,
                        codec: None,
                        audio_source: None,
                    }],
                    video_target_kbps: None,
                    watch_video_kbps: None,
                })
                .await?;
        }
        // Wait briefly for the shard tasks to process the evicted Close commands.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while gateway.sessions() > 2 {
            ensure!(
                tokio::time::Instant::now() < deadline,
                "evicted pending sessions did not drop: {}",
                gateway.sessions()
            );
            sleep(Duration::from_millis(20)).await;
        }

        // Sessions that never receive a STUN packet reap after initial_stun_timeout
        // (1 s here), well before connect_timeout (15 s).
        let reap_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while gateway.sessions() != 0 {
            ensure!(
                tokio::time::Instant::now() < reap_deadline,
                "no-STUN pending sessions were not reaped within initial_stun_timeout"
            );
            sleep(Duration::from_millis(50)).await;
        }

        // Bob can connect more than max_pending_per_member sessions because each
        // connected session releases its pending slot on Event::Connected.
        let mut bob_sessions = Vec::new();
        for track in [10u8, 11, 12] {
            let mut b = browser(&gateway, &bob, &[(Direction::Watch, Kind::Audio, track)]).await?;
            b.wait_connected().await?;
            bob_sessions.push(b);
        }
        ensure!(bob_sessions.len() == 3);

        for b in bob_sessions {
            b.close.notify_one();
        }
        host.endpoint.close(0u8.into(), b"done");
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stun_username_routes_new_session_across_nat_port_reuse() -> Result<()> {
    bounded(async {
        let host = Host::start().await?;
        let gateway = host
            .gateway(|c| {
                c.idle_timeout = Duration::from_secs(30);
                c.connect_timeout = Duration::from_secs(10);
            })
            .await?;
        let alice = host.member("Alice").await?;

        // Bind ONE UDP socket and connect a first session through it.
        let socket = UdpSocket::bind("127.0.0.1:0").await?;
        let local = socket.local_addr()?;

        let run_one = |socket: UdpSocket, session_token: String, track: u8| {
            let gateway = gateway.clone();
            async move {
            let mut peer = str0m_config().build(Instant::now());
            peer.add_local_candidate(Candidate::host(local, "udp")?);
            let mut api = peer.sdp_api();
            let mid = api.add_media(MediaKind::Audio, Flow::RecvOnly, None, None, None);
            let (offer, pending) = api.apply().context("offer")?;
            let answer = gateway
                .answer(rtc::Offer {
                    session: session_token,
                    member_id: None,
                    channel: CHANNEL,
                    sdp: offer.to_sdp_string(),
                    tracks: vec![TrackMap {
                        mid: mid.to_string(),
                        track,
                        generation: None,
                        direction: Direction::Watch,
                        kind: Kind::Audio,
                        codec: None,
                        audio_source: None,
                    }],
                    video_target_kbps: None,
                    watch_video_kbps: None,
                })
                .await?;
            peer.sdp_api()
                .accept_answer(pending, SdpAnswer::from_sdp_string(&answer.sdp)?)?;
            let mut buf = vec![0u8; 2048];
            let deadline = tokio::time::Instant::now() + WAIT;
            loop {
                let wake = loop {
                    match peer.poll_output()? {
                        Output::Timeout(at) => break at,
                        Output::Transmit(t) => {
                            let _ = socket.try_send_to(&t.contents, t.destination);
                        }
                        Output::Event(Event::Connected) => return Ok::<_, anyhow::Error>(socket),
                        Output::Event(_) => {}
                    }
                };
                let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                ensure!(!rem.is_zero(), "session track={track} on reused NAT port never connected");
                tokio::select! {
                    res = socket.recv_from(&mut buf) => {
                        let (n, src) = res?;
                        if let Ok(contents) = buf[..n].try_into() {
                            let _ = peer.handle_input(Input::Receive(
                                Instant::now(),
                                Receive { proto: Protocol::Udp, source: src, destination: local, contents },
                            ));
                        }
                    }
                    _ = tokio::time::sleep_until(wake.into()) => {
                        let _ = peer.handle_input(Input::Timeout(Instant::now()));
                    }
                    _ = sleep(rem) => anyhow::bail!("timed out waiting for ICE/DTLS on reused port (track={track})"),
                }
            }
            }
        };

        // Connect session 1 and abandon it UNCLEANLY (no DTLS close_notify),
        // leaving peer_shards mapped to session 1's shard for `local`.
        let mut sock = run_one(socket, alice.clone(), 1).await?;
        // Now immediately start 4 consecutive new sessions from the EXACT same
        // UDP port so they hit different shards while session 1 is still alive!
        for track in 2u8..=5 {
            sock = run_one(sock, alice.clone(), track).await?;
        }
        drop(sock);
        host.endpoint.close(0u8.into(), b"done");
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn high_bitrate_large_keyframes_deliver_deltas_without_keyframe_loop() -> Result<()> {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    bounded(async {
        let make_vp8 = |n: u16, key: bool, size: usize| -> Vec<u8> {
            let mut f = if key {
                vec![0x50, 0x2a, 0x00, 0x9d, 0x01, 0x2a, 0x00, 0x0f, 0x70, 0x08]
            } else {
                vec![0x51, 0x2a, 0x00]
            };
            f.extend_from_slice(&n.to_be_bytes());
            f.resize(size, (n as u8) ^ 0x5a);
            f
        };

        let bind_large_udp = || -> Result<UdpSocket> {
            let addr: SocketAddr = "127.0.0.1:0".parse()?;
            let raw = socket2::Socket::new(
                socket2::Domain::IPV4,
                socket2::Type::DGRAM,
                Some(socket2::Protocol::UDP),
            )?;
            raw.set_nonblocking(true)?;
            let _ = raw.set_recv_buffer_size(4 * 1024 * 1024);
            let _ = raw.set_send_buffer_size(4 * 1024 * 1024);
            raw.bind(&addr.into())?;
            Ok(UdpSocket::from_std(raw.into())?)
        };

        let host = Host::start().await?;
        let gateway_metrics: &'static noise_relay::health::StreamMetrics =
            Box::leak(Box::default());
        let gateway = host
            .gateway(|c| c.metrics = Some(gateway_metrics))
            .await?;
        let alice = host.member("Alice").await?;
        let bob = host.member("Bob").await?;
        let target_kbps = 30_000u32;
        let native_pub = host
            .native(&alice, json!({"kind":"video","track":21,"codec":"vp8"}))
            .await?;
        let _ = noise_relay::control::video_target(&native_pub, target_kbps).await?;

        let mut peer = str0m_config()
            .set_reordering_size_video(1024)
            .set_send_buffer_video(2048)
            .build(Instant::now());
        let socket = bind_large_udp()?;
        let local = socket.local_addr()?;
        peer.add_local_candidate(Candidate::host(local, "udp")?);
        let mut api = peer.sdp_api();
        let mid = api.add_media(MediaKind::Video, Flow::RecvOnly, None, None, None);
        let (offer, pending) = api.apply().context("offer")?;
        let answer = gateway
            .answer(rtc::Offer {
                session: bob,
                member_id: None,
                video_target_kbps: None,
                watch_video_kbps: Some(target_kbps),
                channel: CHANNEL,
                sdp: offer.to_sdp_string(),
                tracks: vec![TrackMap {
                    mid: mid.to_string(),
                    track: 21,
                    generation: None,
                    direction: Direction::Watch,
                    kind: Kind::Video,
                    codec: Some(rtc::Codec::Vp8),
                    audio_source: None,
                }],
            })
            .await?;
        peer.sdp_api()
            .accept_answer(pending, SdpAnswer::from_sdp_string(&answer.sdp)?)?;

        let (connected_tx, mut connected) = watch::channel(false);
        let frames_kf = Arc::new(AtomicU64::new(0));
        let frames_delta = Arc::new(AtomicU64::new(0));
        let udp_rx_packets = Arc::new(AtomicU64::new(0));
        let udp_tx_errors = Arc::new(AtomicU64::new(0));
        let (fk, fd, urx, utx) = (
            frames_kf.clone(),
            frames_delta.clone(),
            udp_rx_packets.clone(),
            udp_tx_errors.clone(),
        );
        let viewer_task = tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            loop {
                let wake = loop {
                    match peer.poll_output() {
                        Ok(Output::Timeout(at)) => break at,
                        Ok(Output::Transmit(t)) => {
                            if socket.try_send_to(&t.contents, t.destination).is_err() {
                                utx.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        Ok(Output::Event(Event::Connected)) => {
                            connected_tx.send_replace(true);
                        }
                        Ok(Output::Event(Event::MediaData(data))) => {
                            if media::vp8_is_keyframe(&data.data) {
                                fk.fetch_add(1, Ordering::Relaxed);
                            } else {
                                fd.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        Ok(Output::Event(_)) => {}
                        Err(_) => return,
                    }
                };
                tokio::select! {
                    res = socket.recv_from(&mut buf) => {
                        let Ok((n, src)) = res else { continue };
                        urx.fetch_add(1, Ordering::Relaxed);
                        let mut now = Instant::now();
                        if let Ok(contents) = buf[..n].try_into() {
                            let _ = peer.handle_input(Input::Receive(
                                now,
                                Receive { proto: Protocol::Udp, source: src, destination: local, contents },
                            ));
                        }
                        // Drain queued packets in a small batch before re-arming select!
                        // so a 430-packet 4K keyframe does not starve behind timer churn
                        // under parallel debug-test CPU load.
                        for _ in 0..63 {
                            match socket.try_recv_from(&mut buf) {
                                Ok((n, src)) => {
                                    urx.fetch_add(1, Ordering::Relaxed);
                                    now = Instant::now();
                                    if let Ok(contents) = buf[..n].try_into() {
                                        let _ = peer.handle_input(Input::Receive(
                                            now,
                                            Receive { proto: Protocol::Udp, source: src, destination: local, contents },
                                        ));
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                    }
                    _ = tokio::time::sleep_until(wake.into()) => {
                        let _ = peer.handle_input(Input::Timeout(Instant::now()));
                    }
                }
            }
        });
        timeout(WAIT, connected.wait_for(|c| *c)).await??;

        let kf_reqs = Arc::new(AtomicU64::new(0));
        let send_kf_flag = Arc::new(AtomicBool::new(true));
        let kf_task = {
            let conn = native_pub.clone();
            let kf_reqs = kf_reqs.clone();
            let send_kf_flag = send_kf_flag.clone();
            tokio::spawn(async move {
                while noise_relay::control::next_keyframe(&conn).await.is_ok() {
                    kf_reqs.fetch_add(1, Ordering::Relaxed);
                    send_kf_flag.store(true, Ordering::Relaxed);
                }
            })
        };

        // 2160p @ 30 Mbps: 500 KB keyframes (~430 packets) and 118 KB deltas at 30 fps.
        // Use Delay pacing so a debug-build scheduler pause under parallel test load
        // never bursts multiple 118 KB frames back-to-back at 0 ms spacing into the pacer.
        // Unoptimized builds send 10 fps (the keyframe size and the 30 Mbps
        // target are the point of the test, not the frame rate), with a longer
        // send budget and drain, so a debug-build scheduler stall under heavy
        // parallel load neither drops frames nor starves the viewer.
        let (frame_ms, send_budget, drain) = if cfg!(debug_assertions) {
            (100, Duration::from_millis(1000), Duration::from_millis(2500))
        } else {
            (33, Duration::from_millis(250), Duration::from_secs(1))
        };
        let mut frame_pace = tokio::time::interval(Duration::from_millis(frame_ms));
        frame_pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut seq = 0u8;
        let mut sent_kf = 0u64;
        let mut sent_delta = 0u64;
        let mut send_kf_failures = 0u64;
        let mut send_delta_failures = 0u64;
        let mut first_send_error: Option<String> = None;
        for frame_idx in 0..60u16 {
            frame_pace.tick().await;
            let is_kf = send_kf_flag.swap(false, Ordering::Relaxed);
            let payload = make_vp8(frame_idx, is_kf, if is_kf { 500_000 } else { 118_000 });
            let unit = media::encode_video_codec(
                rtc::Codec::Vp8,
                21,
                seq,
                u32::from(frame_idx) * 3000,
                is_kf,
                &payload,
            )?;
            seq = seq.wrapping_add(1);
            match frame::send_video(
                &native_pub,
                unit,
                tokio::time::Instant::now() + send_budget,
            )
            .await
            {
                Ok(()) => {
                    if is_kf {
                        sent_kf += 1;
                    } else {
                        sent_delta += 1;
                    }
                }
                Err(err) => {
                    if is_kf {
                        send_kf_failures += 1;
                    } else {
                        send_delta_failures += 1;
                    }
                    if first_send_error.is_none() {
                        first_send_error = Some(format!("frame={frame_idx} kf={is_kf}: {err:#}"));
                    }
                }
            }
        }
        // Wait for in-flight frames to finish draining under CPU load.
        let drain_deadline = Instant::now() + drain;
        while Instant::now() < drain_deadline
            && frames_kf.load(Ordering::Relaxed) + frames_delta.load(Ordering::Relaxed) < 58
        {
            sleep(Duration::from_millis(20)).await;
        }
        let overview = call(
            &host.owner,
            Some(&host.owner_session),
            "health",
            json!({"op": "overview"}),
        )
        .await?;
        let relay_metrics = &overview["video"]["metrics"];
        let relay_read_drops = relay_metrics["relay_read_drops"].as_u64().unwrap_or(0);
        let relay_full_drops = relay_metrics["relay_full_drops"].as_u64().unwrap_or(0);
        let relay_delivery_drops = relay_metrics["relay_delivery_drops"].as_u64().unwrap_or(0);
        let relay_unconfirmed_deliveries = relay_metrics["relay_unconfirmed_deliveries"]
            .as_u64()
            .unwrap_or(0);
        let gw = gateway_metrics.snapshot();
        let kfs = frames_kf.load(Ordering::Relaxed);
        let deltas = frames_delta.load(Ordering::Relaxed);
        let reqs = kf_reqs.load(Ordering::Relaxed);
        let rx_pkts = udp_rx_packets.load(Ordering::Relaxed);
        let tx_errs = udp_tx_errors.load(Ordering::Relaxed);
        let send_err = first_send_error.as_deref().unwrap_or("none");
        let diag = format!(
            "sent=(kf={sent_kf} delta={sent_delta}) send_fail=(kf={send_kf_failures} delta={send_delta_failures} first={send_err}) \
             relay_drops=(read={relay_read_drops} full={relay_full_drops} delivery={relay_delivery_drops} unconfirmed={relay_unconfirmed_deliveries}) \
             gw=(watch_q_drops={} order_gaps={} shed_events={} shed_frames={} watch_kf_reqs={} max_q_ms={}) \
             viewer=(kfs={kfs} deltas={deltas} kf_reqs={reqs} rx_pkts={rx_pkts} tx_errs={tx_errs})",
            gw.watch_queue_drops,
            gw.watch_order_gaps,
            gw.shed_events,
            gw.shed_frames,
            gw.watch_keyframe_requests,
            gw.max_queue_delay_ms,
        );
        ensure!(
            deltas >= 45,
            "expected high-bitrate 2160p deltas to pass without shedding loop: {diag}"
        );
        ensure!(
            reqs <= 3,
            "expected no keyframe-request storm on clean 30 Mbps link: {diag}"
        );
        kf_task.abort();
        viewer_task.abort();
        native_pub.close(0u8.into(), b"done");
        host.endpoint.close(0u8.into(), b"done");
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn high_bitrate_periodic_large_keyframes_and_voice_deliver_cleanly() -> Result<()> {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    bounded(async {
        let make_vp8 = |n: u16, key: bool, size: usize| -> Vec<u8> {
            let mut f = if key {
                vec![0x50, 0x2a, 0x00, 0x9d, 0x01, 0x2a, 0x00, 0x0f, 0x70, 0x08]
            } else {
                vec![0x51, 0x2a, 0x00]
            };
            f.extend_from_slice(&n.to_be_bytes());
            f.resize(size, (n as u8) ^ 0x5a);
            f
        };

        let bind_large_udp = || -> Result<UdpSocket> {
            let addr: SocketAddr = "127.0.0.1:0".parse()?;
            let raw = socket2::Socket::new(
                socket2::Domain::IPV4,
                socket2::Type::DGRAM,
                Some(socket2::Protocol::UDP),
            )?;
            raw.set_nonblocking(true)?;
            let _ = raw.set_recv_buffer_size(4 * 1024 * 1024);
            let _ = raw.set_send_buffer_size(4 * 1024 * 1024);
            raw.bind(&addr.into())?;
            Ok(UdpSocket::from_std(raw.into())?)
        };

        let host = Host::start().await?;
        let gateway_metrics: &'static noise_relay::health::StreamMetrics =
            Box::leak(Box::default());
        let gateway = host
            .gateway(|c| c.metrics = Some(gateway_metrics))
            .await?;
        let alice = host.member("Alice").await?;
        let bob = host.member("Bob").await?;
        let target_kbps = 30_000u32;
        let native_pub = host
            .native(&alice, json!({"kind":"video","track":21,"codec":"vp8"}))
            .await?;
        let native_audio = host
            .native(&alice, json!({"kind":"audio","track":22,"codec":"opus"}))
            .await?;
        let _ = noise_relay::control::video_target(&native_pub, target_kbps).await?;

        let mut peer = str0m_config()
            .set_reordering_size_video(1024)
            .set_send_buffer_video(2048)
            .build(Instant::now());
        let socket = bind_large_udp()?;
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
                        track: 21,
                        generation: None,
                        direction: Direction::Watch,
                        kind: Kind::Video,
                        codec: Some(rtc::Codec::Vp8),
                        audio_source: None,
                    },
                    TrackMap {
                        mid: audio_mid.to_string(),
                        track: 22,
                        generation: None,
                        direction: Direction::Watch,
                        kind: Kind::Audio,
                        codec: Some(rtc::Codec::Opus),
                        audio_source: None,
                    },
                ],
            })
            .await?;
        peer.sdp_api()
            .accept_answer(pending, SdpAnswer::from_sdp_string(&answer.sdp)?)?;

        let (connected_tx, mut connected) = watch::channel(false);
        let frames_kf = Arc::new(AtomicU64::new(0));
        let frames_delta = Arc::new(AtomicU64::new(0));
        let audio_rx = Arc::new(AtomicU64::new(0));
        let (fk, fd, fa) = (frames_kf.clone(), frames_delta.clone(), audio_rx.clone());
        let viewer_task = tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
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
                            if data.mid == audio_mid {
                                fa.fetch_add(1, Ordering::Relaxed);
                            } else if media::vp8_is_keyframe(&data.data) {
                                fk.fetch_add(1, Ordering::Relaxed);
                            } else {
                                fd.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        Ok(Output::Event(_)) => {}
                        Err(_) => return,
                    }
                };
                tokio::select! {
                    res = socket.recv_from(&mut buf) => {
                        let Ok((n, src)) = res else { continue };
                        let mut now = Instant::now();
                        if let Ok(contents) = buf[..n].try_into() {
                            let _ = peer.handle_input(Input::Receive(
                                now,
                                Receive { proto: Protocol::Udp, source: src, destination: local, contents },
                            ));
                        }
                        for _ in 0..63 {
                            match socket.try_recv_from(&mut buf) {
                                Ok((n, src)) => {
                                    now = Instant::now();
                                    if let Ok(contents) = buf[..n].try_into() {
                                        let _ = peer.handle_input(Input::Receive(
                                            now,
                                            Receive { proto: Protocol::Udp, source: src, destination: local, contents },
                                        ));
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                    }
                    _ = tokio::time::sleep_until(wake.into()) => {
                        let _ = peer.handle_input(Input::Timeout(Instant::now()));
                    }
                }
            }
        });
        timeout(WAIT, connected.wait_for(|c| *c)).await??;

        let kf_reqs = Arc::new(AtomicU64::new(0));
        let send_kf_flag = Arc::new(AtomicBool::new(true));
        let kf_task = {
            let conn = native_pub.clone();
            let kf_reqs = kf_reqs.clone();
            let send_kf_flag = send_kf_flag.clone();
            tokio::spawn(async move {
                while noise_relay::control::next_keyframe(&conn).await.is_ok() {
                    kf_reqs.fetch_add(1, Ordering::Relaxed);
                    send_kf_flag.store(true, Ordering::Relaxed);
                }
            })
        };

        let (frame_ms, send_budget, drain) = if cfg!(debug_assertions) {
            (100, Duration::from_millis(1000), Duration::from_millis(2500))
        } else {
            (33, Duration::from_millis(250), Duration::from_secs(1))
        };
        let mut frame_pace = tokio::time::interval(Duration::from_millis(frame_ms));
        frame_pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut seq = 0u8;
        let mut sent_kf = 0u64;
        let mut sent_delta = 0u64;
        let mut send_kf_failures = 0u64;
        let mut send_delta_failures = 0u64;
        let mut audio_send_errors = 0u64;
        let mut first_send_error: Option<String> = None;
        for frame_idx in 0..36u16 {
            frame_pace.tick().await;
            let voice = media::encode_audio(22, u32::from(frame_idx) * 960, &opus(0x22, frame_idx))?;
            if native_audio.send_datagram(voice).is_err() {
                audio_send_errors += 1;
            }
            let is_kf = send_kf_flag.swap(false, Ordering::Relaxed) || frame_idx % 12 == 0;
            let payload = make_vp8(frame_idx, is_kf, if is_kf { 500_000 } else { 118_000 });
            let unit = media::encode_video_codec(
                rtc::Codec::Vp8,
                21,
                seq,
                u32::from(frame_idx) * 3000,
                is_kf,
                &payload,
            )?;
            seq = seq.wrapping_add(1);
            match frame::send_video(
                &native_pub,
                unit,
                tokio::time::Instant::now() + send_budget,
            )
            .await
            {
                Ok(()) => {
                    if is_kf {
                        sent_kf += 1;
                    } else {
                        sent_delta += 1;
                    }
                }
                Err(err) => {
                    if is_kf {
                        send_kf_failures += 1;
                    } else {
                        send_delta_failures += 1;
                    }
                    if first_send_error.is_none() {
                        first_send_error = Some(format!("frame={frame_idx} kf={is_kf}: {err:#}"));
                    }
                }
            }
        }
        let drain_deadline = Instant::now() + drain;
        while Instant::now() < drain_deadline
            && frames_kf.load(Ordering::Relaxed) + frames_delta.load(Ordering::Relaxed) < 34
        {
            sleep(Duration::from_millis(20)).await;
        }
        let overview = call(
            &host.owner,
            Some(&host.owner_session),
            "health",
            json!({"op": "overview"}),
        )
        .await?;
        let relay_metrics = &overview["video"]["metrics"];
        let relay_read_drops = relay_metrics["relay_read_drops"].as_u64().unwrap_or(0);
        let relay_full_drops = relay_metrics["relay_full_drops"].as_u64().unwrap_or(0);
        let relay_delivery_drops = relay_metrics["relay_delivery_drops"].as_u64().unwrap_or(0);
        let relay_unconfirmed_deliveries = relay_metrics["relay_unconfirmed_deliveries"]
            .as_u64()
            .unwrap_or(0);
        let gw = gateway_metrics.snapshot();
        let kfs = frames_kf.load(Ordering::Relaxed);
        let deltas = frames_delta.load(Ordering::Relaxed);
        let voice_rx = audio_rx.load(Ordering::Relaxed);
        let reqs = kf_reqs.load(Ordering::Relaxed);
        let send_err = first_send_error.as_deref().unwrap_or("none");
        let diag = format!(
            "sent=(kf={sent_kf} delta={sent_delta} audio_err={audio_send_errors}) \
             send_fail=(kf={send_kf_failures} delta={send_delta_failures} first={send_err}) \
             relay_drops=(read={relay_read_drops} full={relay_full_drops} delivery={relay_delivery_drops} unconfirmed={relay_unconfirmed_deliveries}) \
             gw=(watch_q_drops={} order_gaps={} shed_events={} shed_frames={} watch_kf_reqs={} max_q_ms={}) \
             viewer=(kfs={kfs} deltas={deltas} voice={voice_rx} kf_reqs={reqs})",
            gw.watch_queue_drops,
            gw.watch_order_gaps,
            gw.shed_events,
            gw.shed_frames,
            gw.watch_keyframe_requests,
            gw.max_queue_delay_ms,
        );
        ensure!(
            send_kf_failures == 0 && send_delta_failures == 0 && audio_send_errors == 0,
            "unexpected sender failure on clean link: {diag}"
        );
        ensure!(
            relay_unconfirmed_deliveries == 0,
            "expected no unconfirmed relay deliveries on clean link: {diag}"
        );
        ensure!(
            kfs >= 3,
            "expected periodic subsequent 500 KB keyframes to deliver: {diag}"
        );
        ensure!(
            deltas >= 25,
            "expected deltas between periodic 500 KB keyframes to deliver cleanly: {diag}"
        );
        ensure!(
            reqs <= 3,
            "expected no keyframe storm across periodic 500 KB keyframes: {diag}"
        );
        ensure!(
            voice_rx >= 20,
            "expected simultaneous voice to flow alongside periodic 500 KB keyframes: {diag}"
        );
        kf_task.abort();
        viewer_task.abort();
        native_audio.close(0u8.into(), b"done");
        native_pub.close(0u8.into(), b"done");
        host.endpoint.close(0u8.into(), b"done");
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn four_k_reordered_keyframe_passes_video_reordering_buffer() -> Result<()> {
    bounded(async {
        let make_vp8 = |n: u16, size: usize| -> Vec<u8> {
            let mut f = vec![0x50, 0x2a, 0x00, 0x9d, 0x01, 0x2a, 0x00, 0x0f, 0x70, 0x08];
            f.extend_from_slice(&n.to_be_bytes());
            f.resize(size, (n as u8) ^ 0x5a);
            f
        };

        let bind_large_udp = || -> Result<UdpSocket> {
            let addr: SocketAddr = "127.0.0.1:0".parse()?;
            let raw = socket2::Socket::new(
                socket2::Domain::IPV4,
                socket2::Type::DGRAM,
                Some(socket2::Protocol::UDP),
            )?;
            raw.set_nonblocking(true)?;
            let _ = raw.set_recv_buffer_size(4 * 1024 * 1024);
            let _ = raw.set_send_buffer_size(4 * 1024 * 1024);
            raw.bind(&addr.into())?;
            Ok(UdpSocket::from_std(raw.into())?)
        };

        let host = Host::start().await?;
        let gateway = host.gateway(|_| ()).await?;
        let alice = host.member("Alice").await?;
        let native_watch = host
            .native(&host.owner_session, json!({"kind":"watch","tracks":[31]}))
            .await?;

        let mut peer = str0m_config()
            .set_send_buffer_video(2048)
            .build(Instant::now());
        let socket = bind_large_udp()?;
        let local = socket.local_addr()?;
        peer.add_local_candidate(Candidate::host(local, "udp")?);
        let mut api = peer.sdp_api();
        let mid = api.add_media(MediaKind::Video, Flow::SendOnly, None, None, None);
        let (offer, pending) = api.apply().context("offer")?;
        let answer = gateway
            .answer(rtc::Offer {
                session: alice,
                member_id: None,
                video_target_kbps: Some(30_000),
                watch_video_kbps: None,
                channel: CHANNEL,
                sdp: offer.to_sdp_string(),
                tracks: vec![TrackMap {
                    mid: mid.to_string(),
                    track: 31,
                    generation: None,
                    direction: Direction::Publish,
                    kind: Kind::Video,
                    codec: Some(rtc::Codec::Vp8),
                    audio_source: None,
                }],
            })
            .await?;
        peer.sdp_api()
            .accept_answer(pending, SdpAnswer::from_sdp_string(&answer.sdp)?)?;

        let (write, mut writes) = mpsc::unbounded_channel::<Vec<u8>>();
        let (connected_tx, mut connected) = watch::channel(false);
        let primary_ssrc = peer
            .direct_api()
            .stream_tx_by_mid(mid, None)
            .map(|s| *s.ssrc())
            .unwrap_or(0);
        let pub_task = tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            let mut rtp = 0u64;
            let mut held_pkt: Option<(SocketAddr, Vec<u8>)> = None;
            let mut pkt_in_frame = 0usize;
            loop {
                let mut outgoing: Vec<(SocketAddr, Vec<u8>)> = Vec::new();
                let wake = loop {
                    match peer.poll_output() {
                        Ok(Output::Timeout(at)) => break at,
                        Ok(Output::Transmit(t)) => {
                            let is_primary_rtp = t.contents.len() >= 12
                                && (t.contents[0] & 0xc0) == 0x80
                                && !(192..=223).contains(&t.contents[1])
                                && u32::from_be_bytes([
                                    t.contents[8],
                                    t.contents[9],
                                    t.contents[10],
                                    t.contents[11],
                                ]) == primary_ssrc;
                            if is_primary_rtp {
                                let marker = (t.contents[1] & 0x80) != 0;
                                // Reorder packet 1 by 32 packets (within SRTP's 128-packet
                                // replay window) across each ~412-packet 4K keyframe.
                                if pkt_in_frame == 1 && !marker {
                                    held_pkt = Some((t.destination, t.contents.to_vec()));
                                    pkt_in_frame += 1;
                                    continue;
                                }
                                pkt_in_frame += 1;
                                outgoing.push((t.destination, t.contents.to_vec()));
                                if (pkt_in_frame == 34 || marker)
                                    && let Some(pkt) = held_pkt.take()
                                {
                                    outgoing.push(pkt);
                                }
                                if marker {
                                    pkt_in_frame = 0;
                                }
                            } else {
                                outgoing.push((t.destination, t.contents.to_vec()));
                            }
                        }
                        Ok(Output::Event(Event::Connected)) => {
                            connected_tx.send_replace(true);
                        }
                        Ok(Output::Event(_)) => {}
                        Err(_) => return,
                    }
                };
                for (idx, (dst, pkt)) in outgoing.into_iter().enumerate() {
                    let _ = socket.send_to(&pkt, dst).await;
                    if idx > 0 && idx % 64 == 0 {
                        tokio::task::yield_now().await;
                    }
                }
                tokio::select! {
                    res = socket.recv_from(&mut buf) => {
                        let Ok((n, src)) = res else { continue };
                        if let Ok(contents) = buf[..n].try_into() {
                            let _ = peer.handle_input(Input::Receive(
                                Instant::now(),
                                Receive { proto: Protocol::Udp, source: src, destination: local, contents },
                            ));
                        }
                    }
                    Some(data) = writes.recv() => {
                        if let Some(writer) = peer.writer(mid) {
                            let pt_rate = writer
                                .payload_params()
                                .find(|p| p.spec().codec == Codec::Vp8)
                                .map(|p| (p.pt(), p.spec().clock_rate));
                            if let Some((pt, rate)) = pt_rate {
                                rtp += 3000;
                                let _ = writer.write(pt, Instant::now(), MediaTime::new(rtp, rate), data);
                            }
                        }
                    }
                    _ = tokio::time::sleep_until(wake.into()) => {
                        let _ = peer.handle_input(Input::Timeout(Instant::now()));
                    }
                }
            }
        });
        timeout(WAIT, connected.wait_for(|c| *c)).await??;
        // The receive reorder limit counts complete segments, not the
        // roughly 400 individual packets which make up this one picture.
        let expected_size = 460_000usize;
        let mut intact = 0usize;
        for i in 0..3u16 {
            let kf = make_vp8(i, expected_size);
            let _ = write.send(kf);
            let mut stream = timeout(WAIT, native_watch.accept_uni())
                .await
                .with_context(|| format!("4K reordered keyframe {i} never arrived"))??;
            let raw = stream.read_to_end(frame::MAX_FRAME).await?;
            let unit = media::decode(Bytes::from(raw))?;
            ensure!(
                unit.keyframe && unit.payload.len() == expected_size,
                "4K reordered keyframe {i} corrupted: key={} len={} expected={expected_size}",
                unit.keyframe,
                unit.payload.len()
            );
            intact += 1;
        }
        ensure!(intact == 3, "expected 3/3 intact 4K keyframes, got {intact}");
        pub_task.abort();
        native_watch.close(0u8.into(), b"done");
        host.endpoint.close(0u8.into(), b"done");
        Ok(())
    })
    .await
}

/// Fully headless. No window, desktop, microphone or outside host is used.
#[cfg(all(windows, feature = "native-nvidia"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires H.264 and HEVC NVENC, plus ffmpeg"]
async fn native_h26x_through_gateway_decodes_after_format_update() -> Result<()> {
    use noise_relay::{
        client::{Login, publish::{VideoPublisher, VideoColor, VideoFormat}},
        native_video::encoder::{Encoder, EncoderConfig, NativeCodec},
    };
    use std::{io::Write, process::{Command, Stdio}};
    bounded(async {
        let host = Host::start_with(Some(25_000)).await?;
        let gateway = host.gateway(|c| c.video_budget_kbps = Some(25_000)).await?;
        let viewer = host.member("Viewer").await?;
        let login = Login {
            pin: noise_relay::invite::format_pin(&identity::fingerprint(&host.dir.join("client"))?),
            session: host.member("Sender").await?,
            address: host.addr.to_string(),
            invite_hash: String::new(),
            transport: transport::NativeTransport::Udp,
        };
        for (track, codec) in [(21, NativeCodec::H264), (22, NativeCodec::Hevc)] {
            let initial = VideoFormat { width: 320, height: 180, fps: 30, color: VideoColor::Sdr };
            let publisher = VideoPublisher::join_video(
                &login, CHANNEL, track, initial, true, None, codec.media(),
            ).await?;
            let generation = publisher.publication().context("missing format generation")?.generation;
            assert!(publisher.fps_updates);
            // Host::gateway runs separately from product::serve, so no
            // in-process viewer feedback is advertised in this fixture.
            assert!(!publisher.viewer_feedback);
            assert!(!publisher.adaptive_viewer_feedback);
            assert_eq!(noise_relay::control::video_target(&publisher.connection, 3000).await?, 0);
            publisher.update_format(VideoFormat { width: 640, height: 360, fps: 60, ..initial }).await?;
            let mut cfg = str0m_config().clear_codecs();
            if codec == NativeCodec::H264 {
                cfg.codec_config().add_h264(114.into(), Some(115.into()), true, 0x640034);
            } else {
                cfg = cfg.enable_h265(true);
            }
            let (mut receiver, _) = browser_with_config(
                &gateway, &viewer, &[(Direction::Watch, Kind::Video, track)],
                Some(codec.media()), &[(track, generation)], cfg,
            ).await?;
            receiver.wait_connected().await?;
            let frames = {
                let config = EncoderConfig { width: 640, height: 360, fps: 60, kbps: 3000, gop: 60 };
                let mut encoder = Encoder::new_sdr(config, codec)?;
                let mut pixels = vec![128; config.nv12_len()];
                let mut frames = vec![];
                for i in 0..10 {
                    for (n, p) in pixels[..640 * 360].iter_mut().enumerate() {
                        *p = 16 + ((n / 640 + n % 640 + i * 4) % 220) as u8;
                    }
                    let data = encoder.encode(&pixels, i == 4)?;
                    if i >= 4 { frames.push((data, encoder.last_keyframe())); }
                }
                frames
            };
            for (i, (data, key)) in frames.iter().enumerate() {
                publisher.send_frame(i as u8, 90000 + i as u32 * 1500, *key, data,
                    tokio::time::Instant::now() + WAIT).await?;
                sleep(Duration::from_millis(17)).await;
            }
            let mid = receiver.mids[0];
            let seen = collect(&mut receiver, |s| s.get(&mid).is_some_and(|f| f.len() == 6)).await;
            let data = seen.get(&mid).context("no received video")?.concat();
            let fmt = if codec == NativeCodec::H264 { "h264" } else { "hevc" };
            let mut decoder = Command::new("ffmpeg")
                .args(["-hide_banner", "-loglevel", "error", "-xerror", "-threads", "1",
                    "-f", fmt, "-i", "pipe:0", "-f", "framehash", "pipe:1"])
                .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
            decoder.stdin.take().unwrap().write_all(&data)?;
            let output = decoder.wait_with_output()?;
            assert!(output.status.success(), "{fmt} decode failed");
            let hashes = String::from_utf8(output.stdout)?;
            assert_eq!(hashes.lines().filter(|l| !l.starts_with('#')).count(), 6, "{fmt}");
            receiver.close.notify_one();
            publisher.connection.close(0u32.into(), b"done");
        }
        Ok(())
    }).await
}
