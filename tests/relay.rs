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
