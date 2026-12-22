use std::{collections::HashSet, net::SocketAddr, sync::Arc, time::Duration};

use anyhow::{Result, ensure};
use bytes::Bytes;
use noise_relay::{
    control, frame,
    identity::{self, RoomKey},
    relay::{self, Role},
    transport,
};
use quinn::{Connection, Endpoint, ReadError, ReadToEndError, TransportConfig};
use tempfile::TempDir;
use tokio::{
    task::JoinSet,
    time::{Instant, sleep, timeout},
};

#[path = "support/relay_frames.rs"]
mod relay_frames;
use relay_frames::{recv_frames, recv_one_frame};

// Match the active publisher's timer resolution while the loopback proxy
// simulates each network hop. A coarse Windows tick compounds on every RTT.
#[cfg(windows)]
#[path = "../src/windows_timer.rs"]
mod windows_timer;

struct TestRelay {
    _temp: TempDir,
    state: std::path::PathBuf,
    client_dir: std::path::PathBuf,
    key: RoomKey,
    server: Endpoint,
    addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl TestRelay {
    fn start(server_transport: Option<TransportConfig>) -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let state = temp.path().join("state");
        identity::initialize(&state)?;
        let client_dir = state.join("client");
        let key = identity::room_key(&client_dir)?;
        let mut server_config = identity::server_config(&state)?;
        if let Some(transport) = server_transport {
            server_config.transport_config(Arc::new(transport));
        }
        let local: SocketAddr = "127.0.0.1:0".parse()?;
        let server = transport::server(local, server_config)?;
        let addr = server.local_addr()?;
        let task = tokio::spawn(relay::serve(server.clone(), key));
        Ok(Self {
            _temp: temp,
            state,
            client_dir,
            key,
            server,
            addr,
            task,
        })
    }

    fn client(&self, transport: Option<TransportConfig>) -> Result<Endpoint> {
        let local: SocketAddr = "127.0.0.1:0".parse()?;
        let mut config = identity::client_config(&self.client_dir)?;
        if let Some(transport) = transport {
            config.transport_config(Arc::new(transport));
        }
        noise_relay::transport::client_bound(local, config)
    }

    async fn shutdown(self) -> Result<()> {
        self.server.close(0u8.into(), b"done");
        self.task.await?;
        let _ = &self.state;
        Ok(())
    }
}

async fn register(
    endpoint: &Endpoint,
    addr: SocketAddr,
    key: &RoomKey,
    role: Role,
) -> Result<Connection> {
    let conn = endpoint.connect(addr, identity::SERVER_NAME)?.await?;
    relay::join(&conn, &role, key).await?;
    Ok(conn)
}

fn make_frame(track: u8, seq: u16, len: usize) -> Bytes {
    assert!(len >= 4);
    let mut data = vec![0u8; len];
    data[0] = track;
    data[1..3].copy_from_slice(&seq.to_be_bytes());
    for (idx, byte) in data[3..].iter_mut().enumerate() {
        *byte = (track.wrapping_mul(31))
            .wrapping_add(seq as u8)
            .wrapping_add(idx as u8);
    }
    Bytes::from(data)
}

#[tokio::test]
async fn subscriptions_and_room_credentials_are_enforced() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let state = temp.path().join("state");
    identity::initialize(&state)?;
    let client_dir = state.join("client");
    let key = identity::room_key(&client_dir)?;
    assert!(identity::initialize(&state).is_err());
    assert_eq!(key, identity::room_key(&client_dir)?);

    let local: SocketAddr = "127.0.0.1:0".parse()?;
    let server = noise_relay::transport::server(local, identity::server_config(&state)?)?;
    let addr = server.local_addr()?;
    let task = tokio::spawn(relay::serve(server.clone(), key));
    let mut client =
        noise_relay::transport::client_bound(local, identity::client_config(&client_dir)?)?;

    timeout(Duration::from_secs(10), async {
        let mut wrong_key = key;
        wrong_key[0] ^= 1;
        assert!(
            register(&client, addr, &wrong_key, Role::Publish(1))
                .await
                .is_err()
        );
        let publisher_a = register(&client, addr, &key, Role::Publish(1)).await?;
        assert!(
            register(&client, addr, &key, Role::Publish(1))
                .await
                .is_err()
        );
        let publisher_b = register(&client, addr, &key, Role::Publish(2)).await?;
        let viewer_a = register(&client, addr, &key, Role::Watch(vec![1])).await?;
        let viewer_b = register(&client, addr, &key, Role::Watch(vec![2])).await?;
        let all = register(&client, addr, &key, Role::Watch(vec![1, 2])).await?;

        let a = Bytes::from_static(&[1, 10]);
        let b = Bytes::from_static(&[2, 20]);
        publisher_a.send_datagram(a.clone())?;
        assert_eq!(all.read_datagram().await?, a);
        assert_eq!(viewer_a.read_datagram().await?, a);
        publisher_b.send_datagram(b.clone())?;
        assert_eq!(all.read_datagram().await?, b);
        assert_eq!(viewer_b.read_datagram().await?, b);
        // A packet erroneously routed to A would precede the next A packet.
        publisher_a.send_datagram(a.clone())?;
        assert_eq!(viewer_a.read_datagram().await?, a);

        publisher_a.close(0u8.into(), b"done");
        loop {
            if let Ok(next) = register(&client, addr, &key, Role::Publish(1)).await {
                let resumed = Bytes::from_static(&[1, 30]);
                next.send_datagram(resumed.clone())?;
                assert_eq!(viewer_a.read_datagram().await?, resumed);
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        let unrelated = temp.path().join("unrelated");
        identity::initialize(&unrelated)?;
        client.set_default_client_config(identity::client_config(&unrelated.join("client"))?);
        ensure!(
            client.connect(addr, identity::SERVER_NAME)?.await.is_err(),
            "unexpected server identity accepted"
        );
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    client.close(0u8.into(), b"done");
    server.close(0u8.into(), b"done");
    task.await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn independent_frame_streams_deliver_complete_frames_without_order_assumption() -> Result<()>
{
    let relay = TestRelay::start(None)?;
    let client = relay.client(None)?;

    timeout(Duration::from_secs(10), async {
        let pub1 = register(&client, relay.addr, &relay.key, Role::PublishFrames(1)).await?;
        let pub2 = register(&client, relay.addr, &relay.key, Role::PublishFrames(2)).await?;
        let voice_pub = register(&client, relay.addr, &relay.key, Role::Publish(3)).await?;

        let multi_viewer = register(
            &client,
            relay.addr,
            &relay.key,
            Role::WatchFrames(vec![1, 2, 3]),
        )
        .await?;
        let track1_viewer =
            register(&client, relay.addr, &relay.key, Role::WatchFrames(vec![1])).await?;
        let datagram_viewer =
            register(&client, relay.addr, &relay.key, Role::Watch(vec![1, 3])).await?;

        let track1_frames = vec![
            Bytes::from_static(&[1, 0xfe]),
            make_frame(1, 1, 16 * 1024),
            make_frame(1, 2, 64 * 1024),
            make_frame(1, 3, 2 * 1024),
            make_frame(1, 4, 32 * 1024),
        ];
        let track2_frames = vec![
            make_frame(2, 10, 48 * 1024),
            make_frame(2, 11, 512),
            make_frame(2, 12, 24 * 1024),
            make_frame(2, 13, 64 * 1024),
        ];
        let voice_packet = Bytes::from_static(&[3, 42, 43, 44]);

        let expected_track1: HashSet<Bytes> = track1_frames.iter().cloned().collect();
        let expected_all: HashSet<Bytes> = track1_frames
            .iter()
            .chain(track2_frames.iter())
            .cloned()
            .collect();

        let multi_rx = tokio::spawn({
            let viewer = multi_viewer.clone();
            let count = expected_all.len();
            async move { recv_frames(&viewer, count).await }
        });
        let track1_rx = tokio::spawn({
            let viewer = track1_viewer.clone();
            let count = expected_track1.len();
            async move { recv_frames(&viewer, count).await }
        });

        let mut sends = JoinSet::new();
        for data in track1_frames {
            let conn = pub1.clone();
            sends.spawn(async move {
                frame::send(&conn, data, Instant::now() + Duration::from_secs(2)).await
            });
        }
        for data in track2_frames {
            let conn = pub2.clone();
            sends.spawn(async move {
                frame::send(&conn, data, Instant::now() + Duration::from_secs(2)).await
            });
        }
        voice_pub.send_datagram(voice_packet.clone())?;

        while let Some(result) = sends.join_next().await {
            result??;
        }

        assert_eq!(multi_rx.await??, expected_all);
        assert_eq!(track1_rx.await??, expected_track1);
        assert_eq!(multi_viewer.read_datagram().await?, voice_packet);
        assert_eq!(datagram_viewer.read_datagram().await?, voice_packet);

        // Track-1-only viewer must not receive any track-2 frames, and datagram-only
        // viewer must not receive frame streams.
        assert!(
            timeout(Duration::from_millis(120), track1_viewer.accept_uni())
                .await
                .is_err()
        );
        assert!(
            timeout(Duration::from_millis(120), datagram_viewer.accept_uni())
                .await
                .is_err()
        );

        Ok::<_, anyhow::Error>(())
    })
    .await??;

    client.close(0u8.into(), b"done");
    relay.shutdown().await
}

#[tokio::test]
async fn a_failed_first_keyframe_is_retried_only_for_the_cold_subscription() -> Result<()> {
    use noise_relay::rtc::media;

    let relay = TestRelay::start(None)?;
    let endpoint = relay.client(None)?;
    let mut limited = TransportConfig::default();
    limited.stream_receive_window(8192u32.into());
    let slow_client = relay.client(Some(limited))?;
    timeout(Duration::from_secs(8), async {
        let publisher = register(&endpoint, relay.addr, &relay.key, Role::PublishVideo(1)).await?;
        let healthy = register(
            &endpoint,
            relay.addr,
            &relay.key,
            Role::WatchFrames(vec![1]),
        )
        .await?;
        let cold = register(
            &slow_client,
            relay.addr,
            &relay.key,
            Role::WatchFrames(vec![1]),
        )
        .await?;
        control::next_keyframe(&publisher).await?;
        let first = media::encode_av1(1, 0, 0, true, &vec![1; 64 * 1024])?;
        let send = |data| frame::send(&publisher, data, Instant::now() + Duration::from_secs(2));
        send(first.clone()).await?;
        let mut stopped = cold.accept_uni().await?;
        stopped.stop(7u8.into())?;
        assert_eq!(recv_one_frame(&healthy).await?, first);

        // The receiver never requests a keyframe. Deltas alone must prompt
        // the relay to retry the failed startup while the healthy viewer plays.
        let mut seq = 0u8;
        let retry = control::next_keyframe(&publisher);
        tokio::pin!(retry);
        loop {
            seq += 1;
            let delta = media::encode_av1(1, seq, u32::from(seq) * 750, false, &[1])?;
            send(delta.clone()).await?;
            assert_eq!(recv_one_frame(&healthy).await?, delta);
            tokio::select! {
                signal = &mut retry => { signal?; break; }
                _ = sleep(Duration::from_millis(25)) => {}
            }
        }
        // Any delta already in flight when the first write failed is harmless.
        while let Ok(frame) = timeout(Duration::from_millis(40), recv_one_frame(&cold)).await {
            frame?;
        }
        let delta = media::encode_av1(1, seq + 1, 80_000, false, &[1])?;
        send(delta.clone()).await?;
        assert_eq!(recv_one_frame(&healthy).await?, delta);
        assert!(
            timeout(Duration::from_millis(40), cold.accept_uni())
                .await
                .is_err()
        );
        let recovery = media::encode_av1(1, seq + 2, 81_000, true, &[2])?;
        send(recovery.clone()).await?;
        assert_eq!(recv_one_frame(&cold).await?, recovery);
        let resumed = media::encode_av1(1, seq + 3, 82_000, false, &[3])?;
        send(resumed.clone()).await?;
        assert_eq!(recv_one_frame(&cold).await?, resumed);
        control::subscribe(&cold, &[]).await?;
        control::subscribe(&cold, &[1]).await?;
        send(resumed.clone()).await?;
        assert!(
            timeout(Duration::from_millis(40), cold.accept_uni())
                .await
                .is_err()
        );
        control::next_keyframe(&publisher).await?;
        send(first.clone()).await?;
        let mut stream = cold.accept_uni().await?;
        control::request_keyframe(&cold, 1).await?;
        assert!(
            timeout(
                Duration::from_millis(35),
                control::next_keyframe(&publisher)
            )
            .await
            .is_err()
        );
        // Only this subscription's first keyframe may outlive 75 ms of backpressure.
        sleep(Duration::from_millis(75)).await;
        assert_eq!(stream.read_to_end(frame::MAX_FRAME).await?, first);
        send(first.clone()).await?;
        let mut stream = cold.accept_uni().await?;
        sleep(Duration::from_millis(120)).await;
        assert!(matches!(stream.read_to_end(frame::MAX_FRAME).await,
            Err(ReadToEndError::Read(ReadError::Reset(code))) if code == 3u8.into()));

        let opaque = register(&endpoint, relay.addr, &relay.key, Role::PublishFrames(2)).await?;
        control::subscribe(&cold, &[2]).await?;
        let looks_like_delta = media::encode_av1(2, 0, 0, false, &[0])?;
        frame::send(
            &opaque,
            looks_like_delta.clone(),
            Instant::now() + Duration::from_secs(2),
        )
        .await?;
        assert_eq!(recv_one_frame(&cold).await?, looks_like_delta);

        let next = register(&endpoint, relay.addr, &relay.key, Role::PublishVideo(3)).await?;
        control::subscribe(&cold, &[3]).await?;
        control::next_keyframe(&next).await?;
        // Joining a silent track must not consume its startup repair window.
        sleep(Duration::from_millis(550)).await;
        let key = media::encode_av1(3, 0, 0, true, &[10])?;
        frame::send_video(&next, key.clone(), Instant::now() + Duration::from_secs(1)).await?;
        assert_eq!(recv_one_frame(&cold).await?, key);
        let lost_delta = media::encode_av1(3, 1, 750, false, &vec![1; 64 * 1024])?;
        frame::send_video(&next, lost_delta, Instant::now() + Duration::from_secs(1)).await?;
        let mut unread = cold.accept_uni().await?;
        // This viewer is already watching. Failure to forward its next delta
        // must prompt recovery even when it sends no receiver feedback.
        control::next_keyframe(&next).await?;
        assert!(matches!(unread.read_to_end(frame::MAX_FRAME).await,
            Err(ReadToEndError::Read(ReadError::Reset(code))) if code == 3u8.into()));
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    relay.shutdown().await
}

#[tokio::test]
async fn expired_frame_sends_are_discarded_timely() -> Result<()> {
    let relay = TestRelay::start(None)?;
    let normal_client = relay.client(None)?;

    // Slow viewer uses a tight per-stream receive window so unread 32 KiB frames
    // hit QUIC flow control and cannot finish before the relay's 75 ms deadline.
    let mut slow_transport = TransportConfig::default();
    slow_transport.keep_alive_interval(Some(Duration::from_secs(5)));
    slow_transport.max_idle_timeout(Some(Duration::from_secs(15).try_into()?));
    slow_transport.max_concurrent_uni_streams(32u8.into());
    slow_transport.stream_receive_window(8192u32.into());
    slow_transport.receive_window(32768u32.into());
    let slow_client = relay.client(Some(slow_transport))?;

    timeout(Duration::from_secs(10), async {
        let publisher = register(
            &normal_client,
            relay.addr,
            &relay.key,
            Role::PublishFrames(1),
        )
        .await?;
        let healthy_viewer = register(
            &normal_client,
            relay.addr,
            &relay.key,
            Role::WatchFrames(vec![1]),
        )
        .await?;
        let slow_viewer = register(
            &slow_client,
            relay.addr,
            &relay.key,
            Role::WatchFrames(vec![1]),
        )
        .await?;

        // 1. An already-expired deadline fails immediately without sending a frame.
        let started = Instant::now();
        let expired = frame::send(&publisher, make_frame(1, 0, 1024), Instant::now()).await;
        assert!(expired.is_err());
        assert!(started.elapsed() < Duration::from_millis(50));
        assert!(
            timeout(Duration::from_millis(80), healthy_viewer.accept_uni())
                .await
                .is_err()
        );

        // 2. While slow_viewer does not read, large frames still reach healthy_viewer,
        //    and the relay discards/resets slow_viewer's expired forwards promptly.
        let burst = vec![
            make_frame(1, 1, 32 * 1024),
            make_frame(1, 2, 32 * 1024),
            make_frame(1, 3, 32 * 1024),
        ];
        let expected_burst: HashSet<Bytes> = burst.iter().cloned().collect();
        let healthy_rx = tokio::spawn({
            let viewer = healthy_viewer.clone();
            let count = expected_burst.len();
            async move { recv_frames(&viewer, count).await }
        });

        for data in burst {
            frame::send(&publisher, data, Instant::now() + Duration::from_secs(2)).await?;
        }
        assert_eq!(healthy_rx.await??, expected_burst);

        // Wait past the relay's 75 ms frame delivery deadline so stalled forwards reset.
        sleep(Duration::from_millis(160)).await;

        let mut saw_reset = false;
        while let Ok(Ok(mut stream)) =
            timeout(Duration::from_millis(80), slow_viewer.accept_uni()).await
        {
            match stream.read_to_end(frame::MAX_FRAME).await {
                Err(ReadToEndError::Read(ReadError::Reset(code))) => {
                    assert_eq!(code, 3u8.into());
                    saw_reset = true;
                }
                Ok(data) => anyhow::bail!(
                    "expired stalled frame unexpectedly completed ({} bytes)",
                    data.len()
                ),
                Err(other) => anyhow::bail!("unexpected slow viewer read error: {other:?}"),
            }
        }
        ensure!(saw_reset, "expected relay to reset expired frame stream");

        // 3. Once slow_viewer is actively reading, fresh frames succeed for both viewers.
        let fresh = make_frame(1, 4, 16 * 1024);
        let healthy_next = tokio::spawn({
            let viewer = healthy_viewer.clone();
            async move { recv_one_frame(&viewer).await }
        });
        let slow_next = tokio::spawn({
            let viewer = slow_viewer.clone();
            async move { recv_one_frame(&viewer).await }
        });
        frame::send(
            &publisher,
            fresh.clone(),
            Instant::now() + Duration::from_secs(2),
        )
        .await?;
        assert_eq!(healthy_next.await??, fresh);
        assert_eq!(slow_next.await??, fresh);

        Ok::<_, anyhow::Error>(())
    })
    .await??;

    // 4. Direct frame::send deadline expiry against a flow-control-blocked peer.
    timeout(Duration::from_secs(10), async {
        let mut peer_transport = TransportConfig::default();
        peer_transport.stream_receive_window(8192u32.into());
        peer_transport.receive_window(16384u32.into());
        let mut server_config = identity::server_config(&relay.state)?;
        server_config.transport_config(Arc::new(peer_transport));
        let local: SocketAddr = "127.0.0.1:0".parse()?;
        let direct_server = noise_relay::transport::server(local, server_config)?;
        let direct_addr = direct_server.local_addr()?;

        let accept_task = tokio::spawn(async move {
            let incoming = direct_server
                .accept()
                .await
                .ok_or_else(|| anyhow::anyhow!("missing incoming connection"))?;
            Ok::<_, anyhow::Error>(incoming.await?)
        });
        let sender_conn = normal_client
            .connect(direct_addr, identity::SERVER_NAME)?
            .await?;
        let receiver_conn = accept_task.await??;

        let started = Instant::now();
        let result = frame::send(
            &sender_conn,
            make_frame(9, 1, 32 * 1024),
            Instant::now() + Duration::from_millis(60),
        )
        .await;
        let elapsed = started.elapsed();
        assert!(result.is_err());
        assert!(
            elapsed < Duration::from_millis(300),
            "expired send took too long: {elapsed:?}"
        );

        let mut dropped_stream = receiver_conn.accept_uni().await?;
        match dropped_stream.read_to_end(frame::MAX_FRAME).await {
            Err(ReadToEndError::Read(ReadError::Reset(code))) => assert_eq!(code, 3u8.into()),
            other => anyhow::bail!("expected reset code 3, got {other:?}"),
        }

        // Subsequent send succeeds once the receiver actively reads.
        let ok_frame = make_frame(9, 2, 16 * 1024);
        let recv_task = tokio::spawn({
            let conn = receiver_conn.clone();
            async move { recv_one_frame(&conn).await }
        });
        frame::send(
            &sender_conn,
            ok_frame.clone(),
            Instant::now() + Duration::from_secs(2),
        )
        .await?;
        assert_eq!(recv_task.await??, ok_frame);

        sender_conn.close(0u8.into(), b"done");
        receiver_conn.close(0u8.into(), b"done");
        Ok::<_, anyhow::Error>(())
    })
    .await??;

    normal_client.close(0u8.into(), b"done");
    slow_client.close(0u8.into(), b"done");
    relay.shutdown().await
}

#[tokio::test]
async fn keepalive_preserves_idle_sessions_and_cleanup_releases_peers() -> Result<()> {
    let mut server_transport = TransportConfig::default();
    server_transport.max_concurrent_bidi_streams(1u8.into());
    server_transport.max_concurrent_uni_streams(8u8.into());
    server_transport.max_idle_timeout(Some(Duration::from_millis(300).try_into()?));
    server_transport.datagram_send_buffer_size(512 * 1024);
    server_transport.datagram_receive_buffer_size(Some(1024 * 1024));
    let relay = TestRelay::start(Some(server_transport))?;

    let mut keepalive_transport = TransportConfig::default();
    keepalive_transport.keep_alive_interval(Some(Duration::from_millis(80)));
    keepalive_transport.max_idle_timeout(Some(Duration::from_millis(300).try_into()?));
    keepalive_transport.max_concurrent_uni_streams(32u8.into());
    let keepalive_client = relay.client(Some(keepalive_transport))?;

    let mut silent_transport = TransportConfig::default();
    silent_transport.keep_alive_interval(None);
    silent_transport.max_idle_timeout(Some(Duration::from_millis(300).try_into()?));
    silent_transport.max_concurrent_uni_streams(32u8.into());
    let silent_client = relay.client(Some(silent_transport))?;

    timeout(Duration::from_secs(10), async {
        // 1. Keepalive keeps an idle publisher (including an active next_keyframe wait)
        //    and idle viewer connected past the 300 ms idle timeout.
        let publisher = register(
            &keepalive_client,
            relay.addr,
            &relay.key,
            Role::PublishFrames(1),
        )
        .await?;
        let viewer = register(
            &keepalive_client,
            relay.addr,
            &relay.key,
            Role::WatchFrames(vec![1]),
        )
        .await?;
        control::next_keyframe(&publisher).await?;

        let keyframe_wait = tokio::spawn({
            let conn = publisher.clone();
            async move { control::next_keyframe(&conn).await }
        });

        sleep(Duration::from_millis(550)).await;
        assert!(publisher.close_reason().is_none());
        assert!(viewer.close_reason().is_none());

        control::request_keyframe(&viewer, 1).await?;
        keyframe_wait.await??;

        let frame_data = make_frame(1, 1, 2048);
        let recv_task = tokio::spawn({
            let conn = viewer.clone();
            async move { recv_one_frame(&conn).await }
        });
        frame::send(
            &publisher,
            frame_data.clone(),
            Instant::now() + Duration::from_secs(2),
        )
        .await?;
        assert_eq!(recv_task.await??, frame_data);

        // 2. Idle timeout without keepalive cleans up both publisher tracks and
        //    viewer subscriptions on the server.
        let idle_pub = register(
            &silent_client,
            relay.addr,
            &relay.key,
            Role::PublishFrames(2),
        )
        .await?;
        let idle_viewer = register(
            &silent_client,
            relay.addr,
            &relay.key,
            Role::WatchFrames(vec![3]),
        )
        .await?;

        let replacement_pub = timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(conn) = register(
                    &keepalive_client,
                    relay.addr,
                    &relay.key,
                    Role::PublishFrames(2),
                )
                .await
                {
                    return Ok::<_, anyhow::Error>(conn);
                }
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await??;
        assert!(replacement_pub.close_reason().is_none());
        assert!(matches!(
            idle_pub.closed().await,
            quinn::ConnectionError::TimedOut
        ));
        assert!(matches!(
            idle_viewer.closed().await,
            quinn::ConnectionError::TimedOut
        ));

        // Give the server a short margin to run Membership::drop for idle_viewer, then
        // verify no stale subscriber remains on track 3 (no automatic keyframe signal).
        sleep(Duration::from_millis(100)).await;
        let pub3 = register(
            &keepalive_client,
            relay.addr,
            &relay.key,
            Role::PublishFrames(3),
        )
        .await?;
        assert!(
            timeout(Duration::from_millis(120), control::next_keyframe(&pub3))
                .await
                .is_err(),
            "stale timed-out viewer still triggered a keyframe"
        );

        // 3. Explicit disconnect cleans up dynamically updated subscriptions and
        //    releases publisher tracks across roles.
        let dynamic_viewer = register(
            &keepalive_client,
            relay.addr,
            &relay.key,
            Role::WatchFrames(vec![4]),
        )
        .await?;
        control::subscribe(&dynamic_viewer, &[5]).await?;
        dynamic_viewer.close(0u8.into(), b"done");

        sleep(Duration::from_millis(100)).await;
        let pub4 = register(
            &keepalive_client,
            relay.addr,
            &relay.key,
            Role::PublishFrames(4),
        )
        .await?;
        let pub5 = register(
            &keepalive_client,
            relay.addr,
            &relay.key,
            Role::PublishFrames(5),
        )
        .await?;
        assert!(
            timeout(Duration::from_millis(120), control::next_keyframe(&pub4))
                .await
                .is_err()
        );
        assert!(
            timeout(Duration::from_millis(120), control::next_keyframe(&pub5))
                .await
                .is_err()
        );

        pub5.close(0u8.into(), b"done");
        timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(conn) =
                    register(&keepalive_client, relay.addr, &relay.key, Role::Publish(5)).await
                {
                    conn.close(0u8.into(), b"done");
                    return Ok::<_, anyhow::Error>(());
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await??;

        Ok::<_, anyhow::Error>(())
    })
    .await??;

    keepalive_client.close(0u8.into(), b"done");
    silent_client.close(0u8.into(), b"done");
    relay.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn burst_beyond_16_frames_uses_backpressure_without_dropping() -> Result<()> {
    let relay = TestRelay::start(None)?;
    let client = relay.client(None)?;

    timeout(Duration::from_secs(10), async {
        let publisher = register(&client, relay.addr, &relay.key, Role::PublishFrames(1)).await?;
        let viewer = register(&client, relay.addr, &relay.key, Role::WatchFrames(vec![1])).await?;

        let burst: Vec<Bytes> = (0u16..30).map(|i| make_frame(1, i, 24 * 1024)).collect();
        let expected: HashSet<Bytes> = burst.iter().cloned().collect();

        let rx = tokio::spawn({
            let viewer = viewer.clone();
            let count = burst.len();
            async move { recv_frames(&viewer, count).await }
        });

        let mut sends = JoinSet::new();
        for data in burst {
            let conn = publisher.clone();
            sends.spawn(async move {
                frame::send(&conn, data, Instant::now() + Duration::from_secs(2)).await
            });
        }
        while let Some(res) = sends.join_next().await {
            res??;
        }

        assert_eq!(rx.await??, expected);
        Ok::<_, anyhow::Error>(())
    })
    .await??;

    client.close(0u8.into(), b"done");
    relay.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subsequent_large_keyframe_survives_slow_read_and_forward_while_deltas_stay_bounded()
-> Result<()> {
    use noise_relay::rtc::media;

    let relay = TestRelay::start(None)?;
    let normal_client = relay.client(None)?;
    let mut paced_transport = TransportConfig::default();
    paced_transport.stream_receive_window((64 * 1024u32).into());
    paced_transport.receive_window((256 * 1024u32).into());
    let paced_client = relay.client(Some(paced_transport))?;

    timeout(Duration::from_secs(10), async {
        let publisher = register(
            &normal_client,
            relay.addr,
            &relay.key,
            Role::PublishVideo(1),
        )
        .await?;
        let healthy = register(
            &normal_client,
            relay.addr,
            &relay.key,
            Role::WatchFrames(vec![1]),
        )
        .await?;
        let paced = register(
            &paced_client,
            relay.addr,
            &relay.key,
            Role::WatchFrames(vec![1]),
        )
        .await?;
        control::video_target(&publisher, 30_000).await?;
        control::next_keyframe(&publisher).await?;

        // Transition both viewers out of startup (WAITING -> PLAYING).
        let init_kf = media::encode_video(1, 0, 0, true, &vec![0x11; 4096])?;
        frame::send_video(
            &publisher,
            init_kf.clone(),
            Instant::now() + Duration::from_secs(2),
        )
        .await?;
        assert_eq!(recv_one_frame(&healthy).await?, init_kf);
        assert_eq!(recv_one_frame(&paced).await?, init_kf);

        // 1. A subsequent 500 KB keyframe taking > 75 ms on the publisher leg
        //    AND > 75 ms of flow-control pacing on the viewer leg still
        //    delivers intact within the bounded keyframe budget.
        let large_kf = media::encode_video(1, 1, 3000, true, &vec![0x22; 500_000])?;
        let healthy_rx = tokio::spawn({
            let viewer = healthy.clone();
            async move { recv_one_frame(&viewer).await }
        });
        let paced_rx = tokio::spawn({
            let viewer = paced.clone();
            async move {
                let mut stream = viewer.accept_uni().await?;
                sleep(Duration::from_millis(100)).await;
                Ok::<_, anyhow::Error>(Bytes::from(stream.read_to_end(frame::MAX_FRAME).await?))
            }
        });

        let mut slow_kf_stream = publisher.open_uni().await?;
        slow_kf_stream.write_all(&large_kf[..64 * 1024]).await?;
        sleep(Duration::from_millis(105)).await;
        slow_kf_stream.write_all(&large_kf[64 * 1024..]).await?;
        slow_kf_stream.finish()?;
        ensure!(
            slow_kf_stream.stopped().await?.is_none(),
            "relay rejected subsequent large keyframe within bounded keyframe read budget"
        );
        assert_eq!(healthy_rx.await??, large_kf);
        assert_eq!(paced_rx.await??, large_kf);

        // 2. A delta stalling past 75 ms on the publisher leg is still dropped
        //    promptly, and fresh deltas right after still flow cleanly.
        let slow_delta = media::encode_video(1, 2, 6000, false, &vec![0x33; 500_000])?;
        let mut slow_delta_stream = publisher.open_uni().await?;
        slow_delta_stream
            .write_all(&slow_delta[..64 * 1024])
            .await?;
        sleep(Duration::from_millis(115)).await;
        let _ = slow_delta_stream
            .write_all(&slow_delta[64 * 1024..])
            .await;
        let _ = slow_delta_stream.finish();
        ensure!(
            timeout(Duration::from_millis(80), healthy.accept_uni())
                .await
                .is_err(),
            "expired slow delta should not have been forwarded"
        );

        let fresh_delta = media::encode_video(1, 3, 9000, false, &vec![0x44; 8192])?;
        frame::send_video(
            &publisher,
            fresh_delta.clone(),
            Instant::now() + Duration::from_secs(2),
        )
        .await?;
        assert_eq!(recv_one_frame(&healthy).await?, fresh_delta);
        assert_eq!(recv_one_frame(&paced).await?, fresh_delta);

        Ok::<_, anyhow::Error>(())
    })
    .await??;

    normal_client.close(0u8.into(), b"done");
    paced_client.close(0u8.into(), b"done");
    relay.shutdown().await
}

fn bind_large_udp_socket() -> Result<tokio::net::UdpSocket> {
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
    Ok(tokio::net::UdpSocket::from_std(raw.into())?)
}

fn spawn_udp_delay_proxy(
    target: SocketAddr,
    one_way: Duration,
) -> Result<(SocketAddr, JoinSet<()>)> {
    let front = Arc::new(bind_large_udp_socket()?);
    let back = Arc::new(bind_large_udp_socket()?);
    let listen = front.local_addr()?;
    let (c2s_tx, mut c2s_rx) = tokio::sync::mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
    let (s2c_tx, mut s2c_rx) =
        tokio::sync::mpsc::unbounded_channel::<(Instant, SocketAddr, Vec<u8>)>();
    let peer = Arc::new(tokio::sync::Mutex::new(None::<SocketAddr>));
    let mut tasks = JoinSet::new();
    tasks.spawn({
        let front = front.clone();
        let peer = peer.clone();
        async move {
            let mut buf = vec![0u8; 65536];
            loop {
                let Ok((n, src)) = front.recv_from(&mut buf).await else {
                    continue;
                };
                let due = Instant::now() + one_way;
                *peer.lock().await = Some(src);
                let _ = c2s_tx.send((due, buf[..n].to_vec()));
                for _ in 0..63 {
                    match front.try_recv_from(&mut buf) {
                        Ok((n, src)) => {
                            *peer.lock().await = Some(src);
                            let _ = c2s_tx.send((due, buf[..n].to_vec()));
                        }
                        Err(_) => break,
                    }
                }
            }
        }
    });
    tasks.spawn({
        let back = back.clone();
        async move {
            while let Some((at, pkt)) = c2s_rx.recv().await {
                if at > Instant::now() {
                    tokio::time::sleep_until(at).await;
                }
                let _ = back.send_to(&pkt, target).await;
            }
        }
    });
    tasks.spawn({
        let back = back.clone();
        let peer = peer.clone();
        async move {
            let mut buf = vec![0u8; 65536];
            loop {
                let Ok((n, _)) = back.recv_from(&mut buf).await else {
                    continue;
                };
                let due = Instant::now() + one_way;
                if let Some(dst) = *peer.lock().await {
                    let _ = s2c_tx.send((due, dst, buf[..n].to_vec()));
                    for _ in 0..63 {
                        match back.try_recv_from(&mut buf) {
                            Ok((n, _)) => {
                                let _ = s2c_tx.send((due, dst, buf[..n].to_vec()));
                            }
                            Err(_) => break,
                        }
                    }
                }
            }
        }
    });
    tasks.spawn({
        let front = front.clone();
        async move {
            while let Some((at, dst, pkt)) = s2c_rx.recv().await {
                if at > Instant::now() {
                    tokio::time::sleep_until(at).await;
                }
                let _ = front.send_to(&pkt, dst).await;
            }
        }
    });
    Ok((listen, tasks))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wan_rtt_delay_delivers_frames_and_keyframes_without_false_ack_resets() -> Result<()> {
    #[cfg(windows)]
    let _timer = windows_timer::TimerPeriodGuard::acquire();
    use noise_relay::rtc::media;

    let temp = tempfile::tempdir()?;
    let state = temp.path().join("state");
    identity::initialize(&state)?;
    let client_dir = state.join("client");
    let key = identity::room_key(&client_dir)?;
    let pin = identity::fingerprint(&client_dir)?;

    let mut server_transport = TransportConfig::default();
    server_transport.max_concurrent_bidi_streams(4u8.into());
    server_transport.max_concurrent_uni_streams(8u8.into());
    server_transport.max_idle_timeout(Some(Duration::from_secs(15).try_into()?));
    let mut server_cubic = quinn::congestion::CubicConfig::default();
    server_cubic.initial_window(512 * 1024);
    server_transport.congestion_controller_factory(Arc::new(server_cubic));
    let mut server_config = identity::server_config_for(&state, transport::NativeTransport::Udp)?;
    server_config.transport_config(Arc::new(server_transport));

    let local: SocketAddr = "127.0.0.1:0".parse()?;
    let server = transport::NativeTransport::Udp.server(local, server_config)?;
    let server_addr = server.local_addr()?;
    let metrics: &'static noise_relay::health::StreamMetrics = Box::leak(Box::default());
    let server_task = tokio::spawn(relay::serve_with_metrics(
        server.clone(),
        key,
        None,
        metrics,
    ));

    let make_wan_client = || -> Result<Endpoint> {
        let mut client_transport = TransportConfig::default();
        client_transport.keep_alive_interval(Some(Duration::from_secs(5)));
        client_transport.max_idle_timeout(Some(Duration::from_secs(15).try_into()?));
        client_transport.max_concurrent_uni_streams(64u8.into());
        let mut client_cubic = quinn::congestion::CubicConfig::default();
        client_cubic.initial_window(512 * 1024);
        client_transport.congestion_controller_factory(Arc::new(client_cubic));
        let mut config =
            identity::pinned_client_config_for(pin, transport::NativeTransport::Udp)?;
        config.transport_config(Arc::new(client_transport));
        transport::NativeTransport::Udp.client_bound(local, config)
    };

    let pub_client = make_wan_client()?;
    let watch_client = make_wan_client()?;
    // 55 ms each way = ~110 ms RTT on both publisher->relay and relay->viewer
    // legs, exceeding both the 75 ms relay budget and the old 75+25 ms ACK cap.
    let one_way = Duration::from_millis(55);
    let (pub_addr, _pub_proxy) = spawn_udp_delay_proxy(server_addr, one_way)?;
    let (watch_addr, _watch_proxy) = spawn_udp_delay_proxy(server_addr, one_way)?;

    timeout(Duration::from_secs(15), async {
        let publisher = register(&pub_client, pub_addr, &key, Role::PublishVideo(1)).await?;
        let viewer = register(&watch_client, watch_addr, &key, Role::WatchFrames(vec![1])).await?;
        control::next_keyframe(&publisher).await?;

        ensure!(
            publisher.rtt() >= Duration::from_millis(80),
            "expected simulated WAN publisher RTT >= 80 ms, got {:?}",
            publisher.rtt()
        );
        ensure!(
            viewer.rtt() >= Duration::from_millis(80),
            "expected simulated WAN viewer RTT >= 80 ms, got {:?}",
            viewer.rtt()
        );

        let frames = vec![
            media::encode_video(1, 0, 0, true, &vec![0x10; 128 * 1024])?,
            media::encode_video(1, 1, 3000, false, &vec![0x11; 16 * 1024])?,
            media::encode_video(1, 2, 6000, false, &vec![0x12; 16 * 1024])?,
            media::encode_video(1, 3, 9000, false, &vec![0x13; 16 * 1024])?,
            media::encode_video(1, 4, 12_000, false, &vec![0x14; 16 * 1024])?,
            media::encode_video(1, 5, 15_000, true, &vec![0x15; 256 * 1024])?,
            media::encode_video(1, 6, 18_000, false, &vec![0x16; 16 * 1024])?,
            media::encode_video(1, 7, 21_000, false, &vec![0x17; 16 * 1024])?,
            media::encode_video(1, 8, 24_000, false, &vec![0x18; 16 * 1024])?,
            media::encode_video(1, 9, 27_000, false, &vec![0x19; 16 * 1024])?,
        ];
        let expected: HashSet<Bytes> = frames.iter().cloned().collect();
        let rx = tokio::spawn({
            let viewer = viewer.clone();
            let count = frames.len();
            async move { recv_frames(&viewer, count).await }
        });

        for (idx, data) in frames.into_iter().enumerate() {
            let started = Instant::now();
            // Frame 0 uses the normal startup keyframe deadline (75 ms + FIRST_KEYFRAME_GRACE);
            // deltas and the subsequent 256 KB keyframe use the 75 ms steady-state deadline.
            let budget = if idx == 0 {
                Duration::from_millis(75) + frame::FIRST_KEYFRAME_GRACE
            } else {
                Duration::from_millis(75)
            };
            let late = frame::send_video_confirmed(&publisher, data, started + budget)
                .await
                .map_err(|err| anyhow::anyhow!("WAN frame {idx} failed at ~110 ms RTT: {err:#}"))?;
            let elapsed = started.elapsed();
            let path = publisher.stats().path;
            // Deltas (and the startup keyframe within its startup budget) should not be
            // flagged late on an uncongested ~110 ms WAN link; the subsequent 256 KB
            // keyframe against a 75 ms caller deadline may legitimately report late if
            // pacing exceeds 75 ms + min_rtt shift while still delivering cleanly.
            if idx != 5 {
                ensure!(
                    !late,
                    "healthy ~110 ms RTT WAN frame {idx} should not be flagged late \
                     (elapsed={elapsed:?} rtt={:?} min_rtt={:?} cwnd={})",
                    path.rtt,
                    path.min_rtt,
                    path.cwnd
                );
            }
        }

        assert_eq!(rx.await??, expected);
        ensure!(
            timeout(Duration::from_millis(250), control::next_keyframe(&publisher))
                .await
                .is_err(),
            "clean ~110 ms RTT WAN delivery should not trigger spurious relay keyframe repair"
        );
        let snap = metrics.snapshot();
        ensure!(
            snap.relay_read_drops == 0
                && snap.relay_full_drops == 0
                && snap.relay_delivery_drops == 0
                && snap.relay_unconfirmed_deliveries == 0,
            "expected zero relay drops and unconfirmed deliveries on clean ~110 ms WAN link: {snap:?}"
        );
        Ok::<_, anyhow::Error>(())
    })
    .await??;

    pub_client.close(0u8.into(), b"done");
    watch_client.close(0u8.into(), b"done");
    server.close(0u8.into(), b"done");
    server_task.await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_limited_wan_multi_round_deltas_and_keyframes_deliver_cleanly() -> Result<()> {
    #[cfg(windows)]
    let _timer = windows_timer::TimerPeriodGuard::acquire();
    use noise_relay::rtc::media;

    let temp = tempfile::tempdir()?;
    let state = temp.path().join("state");
    identity::initialize(&state)?;
    let client_dir = state.join("client");
    let key = identity::room_key(&client_dir)?;
    let pin = identity::fingerprint(&client_dir)?;

    // Use stock QUIC CUBIC congestion control (no enlarged initial cwnd) so
    // 118 KB deltas and 180 KB keyframes must traverse multiple RTT rounds.
    let server_config = identity::server_config_for(&state, transport::NativeTransport::Udp)?;
    let local: SocketAddr = "127.0.0.1:0".parse()?;
    let server = transport::NativeTransport::Udp.server(local, server_config)?;
    let server_addr = server.local_addr()?;
    let metrics: &'static noise_relay::health::StreamMetrics = Box::leak(Box::default());
    let server_task = tokio::spawn(relay::serve_with_metrics(
        server.clone(),
        key,
        None,
        metrics,
    ));

    let make_stock_udp_client = || -> Result<Endpoint> {
        let config = identity::pinned_client_config_for(pin, transport::NativeTransport::Udp)?;
        transport::NativeTransport::Udp.client_bound(local, config)
    };

    let pub_client = make_stock_udp_client()?;
    let watch_client = make_stock_udp_client()?;
    let blackhole_client = make_stock_udp_client()?;
    let slow_watch_client = make_stock_udp_client()?;
    let local_pub_client = make_stock_udp_client()?;
    // 20 ms each way (~40-60 ms real RTT) on both legs, matching the browser
    // controlled-RTT publisher leg and native multi-round cwnd ramp.
    let one_way = Duration::from_millis(20);
    let (pub_addr, _pub_proxy) = spawn_udp_delay_proxy(server_addr, one_way)?;
    let (watch_addr, _watch_proxy) = spawn_udp_delay_proxy(server_addr, one_way)?;
    // 160 ms each way (~320 ms RTT) exceeds the 75 ms + 175 ms ACK cap to prove
    // publisher send_video_confirmed never treats unconfirmed delivery as Ok,
    // and relay forwarding records relay_unconfirmed_deliveries separately from
    // relay_delivery_drops.
    let (slow_pub_addr, _slow_pub_proxy) =
        spawn_udp_delay_proxy(server_addr, Duration::from_millis(160))?;
    let (slow_watch_addr, _slow_watch_proxy) =
        spawn_udp_delay_proxy(server_addr, Duration::from_millis(160))?;

    timeout(Duration::from_secs(20), async {
        let publisher = register(&pub_client, pub_addr, &key, Role::PublishVideo(1)).await?;
        let viewer = register(&watch_client, watch_addr, &key, Role::WatchFrames(vec![1])).await?;
        control::video_target(&publisher, 30_000).await?;
        control::next_keyframe(&publisher).await?;

        let plan: &[(bool, usize)] = &[
            (true, 8 * 1024),
            (false, 16 * 1024),
            (false, 32 * 1024),
            (false, 64 * 1024),
            (false, 118 * 1024),
            (false, 118 * 1024),
            (false, 118 * 1024),
            (true, 180 * 1024),
            (false, 118 * 1024),
            (false, 118 * 1024),
        ];
        let mut frames = Vec::with_capacity(plan.len());
        for (idx, &(is_kf, size)) in plan.iter().enumerate() {
            frames.push(media::encode_video(
                1,
                idx as u8,
                (idx as u32) * 3000,
                is_kf,
                &vec![(idx as u8).wrapping_add(0x21); size],
            )?);
        }
        let expected: HashSet<Bytes> = frames.iter().cloned().collect();
        let rx = tokio::spawn({
            let viewer = viewer.clone();
            let count = frames.len();
            async move { recv_frames(&viewer, count).await }
        });

        for (idx, data) in frames.into_iter().enumerate() {
            frame::send_video(&publisher, data, Instant::now() + Duration::from_millis(600))
                .await
                .map_err(|err| {
                    anyhow::anyhow!("app-limited WAN frame {idx} failed: {err:#}")
                })?;
            sleep(Duration::from_millis(30)).await;
        }
        assert_eq!(rx.await??, expected);
        ensure!(
            timeout(Duration::from_millis(250), control::next_keyframe(&publisher))
                .await
                .is_err(),
            "app-limited WAN delivery should not trigger spurious relay keyframe repair"
        );
        let clean_snap = metrics.snapshot();
        ensure!(
            clean_snap.relay_read_drops == 0
                && clean_snap.relay_full_drops == 0
                && clean_snap.relay_delivery_drops == 0
                && clean_snap.relay_unconfirmed_deliveries == 0,
            "expected zero relay drops/unconfirmed on clean ~40-60 ms app-limited WAN link: {clean_snap:?}"
        );

        // Unconfirmed delivery past the bounded ACK cap must still fail on the sender.
        let slow_pub = register(&blackhole_client, slow_pub_addr, &key, Role::PublishVideo(2)).await?;
        let small = media::encode_video(2, 0, 0, false, &vec![0x55; 4 * 1024])?;
        let slow_res = frame::send_video_confirmed(
            &slow_pub,
            small,
            Instant::now() + Duration::from_millis(75),
        )
        .await;
        ensure!(
            slow_res.is_err(),
            "unconfirmed ~320 ms RTT uplink delivery must not succeed: {slow_res:?}"
        );
        slow_pub.close(0u8.into(), b"done");

        // On the relay -> viewer leg, an ACK-only timeout past the 75 ms + 175 ms
        // delta cap increments `relay_unconfirmed_deliveries` rather than `relay_delivery_drops`.
        let local_pub =
            register(&local_pub_client, server_addr, &key, Role::PublishFrames(3)).await?;
        let _slow_viewer =
            register(&slow_watch_client, slow_watch_addr, &key, Role::WatchFrames(vec![3])).await?;
        frame::send(
            &local_pub,
            make_frame(3, 0, 4 * 1024),
            Instant::now() + Duration::from_secs(2),
        )
        .await?;
        let wait_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < wait_deadline
            && metrics.snapshot().relay_unconfirmed_deliveries == 0
        {
            sleep(Duration::from_millis(20)).await;
        }
        let after_slow = metrics.snapshot();
        ensure!(
            after_slow.relay_unconfirmed_deliveries >= 1 && after_slow.relay_delivery_drops == 0,
            "expected ~320 ms RTT relay ACK timeout to count as relay_unconfirmed_deliveries without delivery_drops: {after_slow:?}"
        );
        local_pub.close(0u8.into(), b"done");

        Ok::<_, anyhow::Error>(())
    })
    .await??;

    pub_client.close(0u8.into(), b"done");
    watch_client.close(0u8.into(), b"done");
    blackhole_client.close(0u8.into(), b"done");
    slow_watch_client.close(0u8.into(), b"done");
    local_pub_client.close(0u8.into(), b"done");
    server.close(0u8.into(), b"done");
    server_task.await?;
    Ok(())
}
