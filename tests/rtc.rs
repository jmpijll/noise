//! End-to-end tests of the WebRTC gateway: str0m peers stand in for browsers
//! and exchange Opus and VP8 media with native relay sessions on a real host.
//!
//! No external network: every socket binds 127.0.0.1. Every wait is bounded.
use std::{
    collections::HashMap,
    future::Future,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use bytes::Bytes;
use noise_relay::{
    accounts, frame,
    identity::{self},
    product,
    rtc::{self, Direction, Kind, TrackMap, media},
    transport,
};
use quinn::{Connection, Endpoint};
use ring::rand::{SecureRandom, SystemRandom};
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

async fn bounded<T>(work: impl Future<Output = Result<T>>) -> Result<T> {
    timeout(TEST_LIMIT, work)
        .await
        .context("test exceeded its time limit")?
}

fn random_secret() -> String {
    let mut bytes = [0u8; 32];
    SystemRandom::new().fill(&mut bytes).unwrap();
    URL_SAFE_NO_PAD.encode(bytes)
}

fn hour_from_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        + 3600
}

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
    let mut peer = str0m_config().enable_av1(true).build(Instant::now());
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
            video_target_kbps: None,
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
    Ok(Browser {
        mids,
        write,
        received,
        connected,
        closed,
        close,
        keyframe_requests,
        remb,
        task,
    })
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
                    .find(|p| matches!(p.spec().codec, Codec::Opus | Codec::Vp8 | Codec::Av1))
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
                    video_target_kbps: None,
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
                video_target_kbps: None,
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
                video_target_kbps: None,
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
        // 3000 kbps for video: one viewer gets the full allocation, two
        // viewers share it at 1500 each.
        let host = Host::start_with(Some(3_000)).await?;
        let gateway = host.gateway(|c| c.video_budget_kbps = Some(3_000)).await?;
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

        // Nobody watches: the cap is the floor (150) plus the audio allowance.
        expect_remb(&mut publisher, 150 + 128).await?;
        // One viewer: the host grants the full request, so the cap is lifted.
        let first = host
            .native(&host.owner_session, json!({"kind":"watch","tracks":[40]}))
            .await?;
        expect_remb(&mut publisher, 3_000 + 128).await?;
        // A second viewer halves the budget per copy.
        let second = host
            .native(&bob, json!({"kind":"watch","tracks":[40]}))
            .await?;
        expect_remb(&mut publisher, 1_500 + 128).await?;
        // The viewer leaves and the rate is restored.
        second.close(0u8.into(), b"leaving");
        expect_remb(&mut publisher, 3_000 + 128).await?;
        // And again when the last viewer leaves.
        first.close(0u8.into(), b"leaving");
        expect_remb(&mut publisher, 150 + 128).await?;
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
