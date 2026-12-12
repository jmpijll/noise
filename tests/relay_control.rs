use std::{collections::HashSet, net::SocketAddr, time::Duration};

use anyhow::{Result, ensure};
use bytes::Bytes;
use noise_relay::{
    control, frame,
    identity::{self, RoomKey},
    relay::{self, Role},
};
use quinn::{Connection, ConnectionError, Endpoint};
use tempfile::TempDir;
use tokio::time::{Instant, sleep, timeout};

#[path = "support/relay_frames.rs"]
mod relay_frames;
use relay_frames::{recv_frames, recv_one_frame};

struct TestRelay {
    _temp: TempDir,
    key: RoomKey,
    server: Endpoint,
    client: Endpoint,
    addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl TestRelay {
    fn start() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let state = temp.path().join("state");
        identity::initialize(&state)?;
        let client_dir = state.join("client");
        let key = identity::room_key(&client_dir)?;
        let local: SocketAddr = "127.0.0.1:0".parse()?;
        let server = Endpoint::server(identity::server_config(&state)?, local)?;
        let addr = server.local_addr()?;
        let task = tokio::spawn(relay::serve(server.clone(), key));
        let mut client = Endpoint::client(local)?;
        client.set_default_client_config(identity::client_config(&client_dir)?);
        Ok(Self {
            _temp: temp,
            key,
            server,
            client,
            addr,
            task,
        })
    }

    async fn register(&self, role: Role) -> Result<Connection> {
        let conn = self
            .client
            .connect(self.addr, identity::SERVER_NAME)?
            .await?;
        relay::join(&conn, &role, &self.key).await?;
        Ok(conn)
    }

    async fn shutdown(self) -> Result<()> {
        self.client.close(0u8.into(), b"done");
        self.server.close(0u8.into(), b"done");
        self.task.await?;
        Ok(())
    }
}

async fn send_frame(conn: &Connection, data: Bytes) -> Result<()> {
    frame::send(conn, data, Instant::now() + Duration::from_secs(2)).await
}

#[tokio::test]
async fn viewer_subscription_changes_and_role_isolation() -> Result<()> {
    let relay = TestRelay::start()?;

    timeout(Duration::from_secs(10), async {
        let frame_pub1 = relay.register(Role::PublishFrames(1)).await?;
        let frame_pub2 = relay.register(Role::PublishFrames(2)).await?;
        let dgram_pub3 = relay.register(Role::Publish(3)).await?;
        let dgram_pub4 = relay.register(Role::Publish(4)).await?;

        // Track exclusivity applies across Publish and PublishFrames roles.
        assert!(relay.register(Role::Publish(1)).await.is_err());
        assert!(relay.register(Role::PublishFrames(3)).await.is_err());

        let frame_viewer = relay.register(Role::WatchFrames(vec![1])).await?;
        let dgram_viewer = relay.register(Role::Watch(vec![3])).await?;

        // Consume initial automatic keyframe notifications.
        control::next_keyframe(&frame_pub1).await?;
        control::next_keyframe(&dgram_pub3).await?;

        // Role isolation on control requests: publishers cannot subscribe or request keyframes,
        // and viewers cannot call next_keyframe or request keyframes for unsubscribed tracks.
        // Denied requests keep the connection alive.
        assert!(control::subscribe(&frame_pub1, &[1]).await.is_err());
        assert!(control::request_keyframe(&frame_pub1, 1).await.is_err());
        assert!(control::subscribe(&dgram_pub3, &[3]).await.is_err());
        assert!(control::request_keyframe(&dgram_pub3, 3).await.is_err());
        assert!(control::next_keyframe(&frame_viewer).await.is_err());
        assert!(control::next_keyframe(&dgram_viewer).await.is_err());
        assert!(control::request_keyframe(&frame_viewer, 2).await.is_err());
        assert!(control::request_keyframe(&dgram_viewer, 4).await.is_err());

        // Switch frame viewer from [1] -> [2].
        control::subscribe(&frame_viewer, &[2]).await?;
        control::next_keyframe(&frame_pub2).await?;

        let f1 = Bytes::from_static(&[1, 11]);
        let f2 = Bytes::from_static(&[2, 22]);
        send_frame(&frame_pub1, f1.clone()).await?;
        send_frame(&frame_pub2, f2.clone()).await?;
        assert_eq!(recv_one_frame(&frame_viewer).await?, f2);
        assert!(
            timeout(Duration::from_millis(120), frame_viewer.accept_uni())
                .await
                .is_err()
        );

        // Switch frame viewer from [2] -> [1, 2]; both tracks arrive without ordering assumption.
        control::subscribe(&frame_viewer, &[1, 2]).await?;
        control::next_keyframe(&frame_pub1).await?;
        let f1_b = Bytes::from_static(&[1, 12]);
        let f2_b = Bytes::from_static(&[2, 23]);
        let expected: HashSet<Bytes> = [f1_b.clone(), f2_b.clone()].into_iter().collect();
        let rx = tokio::spawn({
            let viewer = frame_viewer.clone();
            async move { recv_frames(&viewer, 2).await }
        });
        send_frame(&frame_pub1, f1_b).await?;
        send_frame(&frame_pub2, f2_b).await?;
        assert_eq!(rx.await??, expected);

        // Switch datagram viewer from [3] -> [4].
        control::subscribe(&dgram_viewer, &[4]).await?;
        control::next_keyframe(&dgram_pub4).await?;
        let d3 = Bytes::from_static(&[3, 33]);
        let d4 = Bytes::from_static(&[4, 44]);
        dgram_pub3.send_datagram(d3)?;
        dgram_pub4.send_datagram(d4.clone())?;
        assert_eq!(dgram_viewer.read_datagram().await?, d4);
        assert!(
            timeout(Duration::from_millis(120), dgram_viewer.read_datagram())
                .await
                .is_err()
        );

        // Role isolation on media: a subscriber sending a datagram or frame is closed by the
        // relay and its media is never forwarded to other subscribers.
        let bad_dgram_viewer = relay.register(Role::Watch(vec![4])).await?;
        bad_dgram_viewer.send_datagram(Bytes::from_static(&[4, 99]))?;
        match bad_dgram_viewer.closed().await {
            ConnectionError::ApplicationClosed(close) => assert_eq!(close.error_code, 2u8.into()),
            other => anyhow::bail!("expected application close code 2, got {other:?}"),
        }
        assert!(
            timeout(Duration::from_millis(120), dgram_viewer.read_datagram())
                .await
                .is_err()
        );

        // Datagram-only viewer subscribed to a PublishFrames track does not receive frame streams.
        control::subscribe(&dgram_viewer, &[1]).await?;
        send_frame(&frame_pub1, Bytes::from_static(&[1, 13])).await?;
        assert_eq!(
            recv_one_frame(&frame_viewer).await?,
            Bytes::from_static(&[1, 13])
        );
        assert!(
            timeout(Duration::from_millis(120), dgram_viewer.accept_uni())
                .await
                .is_err()
        );

        let bad_frame_viewer = relay.register(Role::WatchFrames(vec![1])).await?;
        let _ = send_frame(&bad_frame_viewer, Bytes::from_static(&[1, 99])).await;
        match bad_frame_viewer.closed().await {
            ConnectionError::ApplicationClosed(close) => assert_eq!(close.error_code, 2u8.into()),
            other => anyhow::bail!("expected application close code 2, got {other:?}"),
        }
        assert!(
            timeout(Duration::from_millis(120), frame_viewer.accept_uni())
                .await
                .is_err()
        );

        Ok::<_, anyhow::Error>(())
    })
    .await??;

    relay.shutdown().await
}

#[tokio::test]
async fn keyframe_arrival_when_joining_before_and_after_publisher() -> Result<()> {
    let relay = TestRelay::start()?;

    timeout(Duration::from_secs(10), async {
        // 1. Frame viewer joins BEFORE frame publisher.
        let early_frame_viewer = relay.register(Role::WatchFrames(vec![1])).await?;
        // Explicit keyframe request before any publisher exists is denied without closing viewer.
        assert!(
            control::request_keyframe(&early_frame_viewer, 1)
                .await
                .is_err()
        );
        assert!(early_frame_viewer.close_reason().is_none());

        let late_frame_pub = relay.register(Role::PublishFrames(1)).await?;
        control::next_keyframe(&late_frame_pub).await?;
        assert!(
            timeout(
                Duration::from_millis(120),
                control::next_keyframe(&late_frame_pub)
            )
            .await
            .is_err()
        );

        // 2. Frame viewer joins AFTER frame publisher.
        let early_frame_pub = relay.register(Role::PublishFrames(2)).await?;
        assert!(
            timeout(
                Duration::from_millis(120),
                control::next_keyframe(&early_frame_pub)
            )
            .await
            .is_err()
        );
        let wait_after = tokio::spawn({
            let pub_conn = early_frame_pub.clone();
            async move { control::next_keyframe(&pub_conn).await }
        });
        let _late_frame_viewer = relay.register(Role::WatchFrames(vec![2])).await?;
        wait_after.await??;

        // 3. Same before/after arrival behavior for datagram publisher/viewer pairs.
        let _early_dgram_viewer = relay.register(Role::Watch(vec![3])).await?;
        let late_dgram_pub = relay.register(Role::Publish(3)).await?;
        control::next_keyframe(&late_dgram_pub).await?;

        let early_dgram_pub = relay.register(Role::Publish(4)).await?;
        let wait_dgram = tokio::spawn({
            let pub_conn = early_dgram_pub.clone();
            async move { control::next_keyframe(&pub_conn).await }
        });
        let _late_dgram_viewer = relay.register(Role::Watch(vec![4])).await?;
        wait_dgram.await??;

        Ok::<_, anyhow::Error>(())
    })
    .await??;

    relay.shutdown().await
}

#[tokio::test]
async fn automatic_and_explicit_keyframe_requests_coalesce_per_track() -> Result<()> {
    let relay = TestRelay::start()?;

    timeout(Duration::from_secs(10), async {
        let pub1 = relay.register(Role::PublishFrames(1)).await?;
        let pub2 = relay.register(Role::PublishFrames(2)).await?;

        // Automatic request on viewer join targets only the subscribed track.
        let viewer1 = relay.register(Role::WatchFrames(vec![1])).await?;
        control::next_keyframe(&pub1).await?;
        assert!(
            timeout(Duration::from_millis(120), control::next_keyframe(&pub2))
                .await
                .is_err()
        );

        // Explicit request while publisher is actively waiting in next_keyframe.
        let active_wait = tokio::spawn({
            let conn = pub1.clone();
            async move { control::next_keyframe(&conn).await }
        });
        sleep(Duration::from_millis(30)).await;
        control::request_keyframe(&viewer1, 1).await?;
        active_wait.await??;

        // Coalescing: multiple explicit requests + a newly joining viewer before the publisher
        // polls again collapse into a single next_keyframe wakeup.
        control::request_keyframe(&viewer1, 1).await?;
        control::request_keyframe(&viewer1, 1).await?;
        let _viewer2 = relay.register(Role::WatchFrames(vec![1])).await?;

        control::next_keyframe(&pub1).await?;
        assert!(
            timeout(Duration::from_millis(120), control::next_keyframe(&pub1))
                .await
                .is_err(),
            "multiple unconsumed keyframe requests should coalesce into one signal"
        );

        // Explicit request for an unsubscribed track is denied and does not wake pub2.
        assert!(control::request_keyframe(&viewer1, 2).await.is_err());
        assert!(
            timeout(Duration::from_millis(120), control::next_keyframe(&pub2))
                .await
                .is_err()
        );

        Ok::<_, anyhow::Error>(())
    })
    .await??;

    relay.shutdown().await
}

#[tokio::test]
async fn empty_subscription_pauses_and_resumes_delivery() -> Result<()> {
    let relay = TestRelay::start()?;

    timeout(Duration::from_secs(10), async {
        // Initial join requires at least one track; pausing happens via control::subscribe(&[]).
        assert!(relay.register(Role::Watch(vec![])).await.is_err());
        assert!(relay.register(Role::WatchFrames(vec![])).await.is_err());

        let pub1 = relay.register(Role::PublishFrames(1)).await?;
        let viewer = relay.register(Role::WatchFrames(vec![1])).await?;
        control::next_keyframe(&pub1).await?;

        let before_pause = Bytes::from_static(&[1, 1]);
        send_frame(&pub1, before_pause.clone()).await?;
        assert_eq!(recv_one_frame(&viewer).await?, before_pause);

        // Pause viewing with an empty subscription set.
        control::subscribe(&viewer, &[]).await?;
        send_frame(&pub1, Bytes::from_static(&[1, 2])).await?;
        assert!(
            timeout(Duration::from_millis(120), viewer.accept_uni())
                .await
                .is_err()
        );
        assert!(control::request_keyframe(&viewer, 1).await.is_err());
        assert!(
            timeout(Duration::from_millis(120), control::next_keyframe(&pub1))
                .await
                .is_err()
        );

        // Resume viewing: triggers an automatic keyframe and restores frame + control delivery.
        control::subscribe(&viewer, &[1]).await?;
        control::next_keyframe(&pub1).await?;

        let after_resume = Bytes::from_static(&[1, 3]);
        send_frame(&pub1, after_resume.clone()).await?;
        assert_eq!(recv_one_frame(&viewer).await?, after_resume);

        let kf_wait = tokio::spawn({
            let conn = pub1.clone();
            async move { control::next_keyframe(&conn).await }
        });
        sleep(Duration::from_millis(30)).await;
        control::request_keyframe(&viewer, 1).await?;
        kf_wait.await??;

        // Datagram viewers can also pause with an empty subscription and resume later.
        let dgram_pub = relay.register(Role::Publish(2)).await?;
        let dgram_viewer = relay.register(Role::Watch(vec![2])).await?;
        control::next_keyframe(&dgram_pub).await?;
        control::subscribe(&dgram_viewer, &[]).await?;
        dgram_pub.send_datagram(Bytes::from_static(&[2, 1]))?;
        assert!(
            timeout(Duration::from_millis(120), dgram_viewer.read_datagram())
                .await
                .is_err()
        );
        control::subscribe(&dgram_viewer, &[2]).await?;
        control::next_keyframe(&dgram_pub).await?;
        let resumed = Bytes::from_static(&[2, 2]);
        dgram_pub.send_datagram(resumed.clone())?;
        assert_eq!(dgram_viewer.read_datagram().await?, resumed);

        Ok::<_, anyhow::Error>(())
    })
    .await??;

    relay.shutdown().await
}

#[tokio::test]
async fn repeated_subscribe_is_idempotent_and_deduplicates_tracks() -> Result<()> {
    let relay = TestRelay::start()?;

    timeout(Duration::from_secs(10), async {
        let pub1 = relay.register(Role::PublishFrames(1)).await?;
        let pub2 = relay.register(Role::PublishFrames(2)).await?;
        // Duplicate track IDs in the initial join are also deduplicated.
        let viewer = relay.register(Role::WatchFrames(vec![1, 1])).await?;
        control::next_keyframe(&pub1).await?;

        // Re-subscribing to the same track (including duplicates) neither triggers a
        // redundant keyframe nor duplicates delivered frames.
        control::subscribe(&viewer, &[1]).await?;
        control::subscribe(&viewer, &[1, 1]).await?;
        assert!(
            timeout(Duration::from_millis(120), control::next_keyframe(&pub1))
                .await
                .is_err()
        );

        let f1 = Bytes::from_static(&[1, 10]);
        send_frame(&pub1, f1.clone()).await?;
        assert_eq!(recv_one_frame(&viewer).await?, f1);
        assert!(
            timeout(Duration::from_millis(120), viewer.accept_uni())
                .await
                .is_err(),
            "repeated subscribe caused duplicate frame delivery"
        );

        // Adding track 2 alongside existing track 1 with duplicates only triggers keyframe on 2.
        control::subscribe(&viewer, &[2, 1, 2, 1]).await?;
        control::next_keyframe(&pub2).await?;
        assert!(
            timeout(Duration::from_millis(120), control::next_keyframe(&pub1))
                .await
                .is_err()
        );

        let f1_b = Bytes::from_static(&[1, 11]);
        let f2 = Bytes::from_static(&[2, 20]);
        let expected: HashSet<Bytes> = [f1_b.clone(), f2.clone()].into_iter().collect();
        let rx = tokio::spawn({
            let viewer = viewer.clone();
            async move { recv_frames(&viewer, 2).await }
        });
        send_frame(&pub1, f1_b).await?;
        send_frame(&pub2, f2).await?;
        assert_eq!(rx.await??, expected);
        assert!(
            timeout(Duration::from_millis(120), viewer.accept_uni())
                .await
                .is_err()
        );

        // Subscription bound: MAX_TRACKS succeeds, MAX_TRACKS + 1 is rejected.
        let at_limit: Vec<u8> = (1..=control::MAX_TRACKS as u8).collect();
        control::subscribe(&viewer, &at_limit).await?;
        let over_limit: Vec<u8> = (1..=(control::MAX_TRACKS as u8 + 1)).collect();
        assert!(control::subscribe(&viewer, &over_limit).await.is_err());

        Ok::<_, anyhow::Error>(())
    })
    .await??;

    relay.shutdown().await
}

#[tokio::test]
async fn cancelling_publisher_control_long_poll_keeps_session_healthy() -> Result<()> {
    let relay = TestRelay::start()?;

    timeout(Duration::from_secs(10), async {
        let pub1 = relay.register(Role::PublishFrames(1)).await?;
        let viewer = relay.register(Role::WatchFrames(vec![1])).await?;
        control::next_keyframe(&pub1).await?;

        // Back-to-back cancellations with no delay between polls must also free the
        // single concurrent bidi stream slot cleanly.
        for _ in 0..2 {
            assert!(
                timeout(Duration::from_millis(60), control::next_keyframe(&pub1))
                    .await
                    .is_err()
            );
        }
        assert!(pub1.close_reason().is_none());

        // Repeatedly cancel an idle next_keyframe long-poll interleaved with frame sends;
        // the publisher session must stay healthy throughout.
        for seq in 0u8..3 {
            assert!(
                timeout(Duration::from_millis(80), control::next_keyframe(&pub1))
                    .await
                    .is_err()
            );
            assert!(pub1.close_reason().is_none());

            let frame_data = Bytes::from(vec![1, seq]);
            send_frame(&pub1, frame_data.clone()).await?;
            assert_eq!(recv_one_frame(&viewer).await?, frame_data);
        }

        // A keyframe requested after cancellations is delivered on the next poll.
        control::request_keyframe(&viewer, 1).await?;
        control::next_keyframe(&pub1).await?;

        // Media continues flowing while a new next_keyframe long-poll is actively waiting,
        // and an explicit keyframe request resolves that active wait.
        let active_wait = tokio::spawn({
            let conn = pub1.clone();
            async move { control::next_keyframe(&conn).await }
        });
        let concurrent_frame = Bytes::from_static(&[1, 99]);
        send_frame(&pub1, concurrent_frame.clone()).await?;
        assert_eq!(recv_one_frame(&viewer).await?, concurrent_frame);

        control::request_keyframe(&viewer, 1).await?;
        active_wait.await??;

        Ok::<_, anyhow::Error>(())
    })
    .await??;

    relay.shutdown().await
}

#[tokio::test]
async fn forwarded_video_keyframe_covers_pending_request_but_not_a_later_loss() -> Result<()> {
    use noise_relay::rtc::media::{AV1, FLAG_KEYFRAME, VIDEO_HEADER};

    let relay = TestRelay::start()?;
    timeout(Duration::from_secs(10), async {
        let publisher = relay.register(Role::PublishVideo(1)).await?;
        let first = relay.register(Role::WatchFrames(vec![1])).await?;
        control::next_keyframe(&publisher).await?;
        let second = relay.register(Role::WatchFrames(vec![1])).await?;
        control::request_keyframe(&second, 1).await?;
        let mut unit = vec![0; VIDEO_HEADER + 1];
        unit[..3].copy_from_slice(&[1, AV1, FLAG_KEYFRAME]);
        let unit = Bytes::from(unit);
        send_frame(&publisher, unit.clone()).await?;
        let (a, b) = tokio::try_join!(recv_one_frame(&first), recv_one_frame(&second))?;
        assert_eq!(a, unit);
        assert_eq!(b, unit);

        // Keep the same request open through the 500 ms publisher cooldown.
        // It must only complete once the viewer reports another loss.
        let next = control::next_keyframe(&publisher);
        tokio::pin!(next);
        assert!(timeout(Duration::from_millis(750), &mut next).await.is_err());
        control::request_keyframe(&first, 1).await?;
        next.await?;
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    relay.shutdown().await
}

#[tokio::test]
async fn publisher_keyframe_requests_are_rate_limited() -> Result<()> {
    let relay = TestRelay::start()?;

    timeout(Duration::from_secs(10), async {
        let pub1 = relay.register(Role::PublishFrames(1)).await?;
        let viewer1 = relay.register(Role::WatchFrames(vec![1])).await?;
        let viewer2 = relay.register(Role::WatchFrames(vec![1])).await?;

        // First join keyframe is delivered immediately.
        control::next_keyframe(&pub1).await?;

        // A rapid burst of 10 keyframe requests across two viewers must be
        // coalesced and rate-limited to the relay's 500 ms publisher interval.
        let started = Instant::now();
        for _ in 0..5 {
            control::request_keyframe(&viewer1, 1).await?;
            control::request_keyframe(&viewer2, 1).await?;
        }
        control::next_keyframe(&pub1).await?;
        let elapsed = started.elapsed();
        ensure!(
            elapsed >= Duration::from_millis(400),
            "second keyframe notification arrived too quickly ({elapsed:?}); expected >= 400ms rate limit"
        );
        // No extra queued notifications should fire immediately after the coalesced one.
        ensure!(
            timeout(Duration::from_millis(150), control::next_keyframe(&pub1))
                .await
                .is_err(),
            "burst produced uncoalesced extra keyframe notification"
        );

        Ok::<_, anyhow::Error>(())
    })
    .await??;

    relay.shutdown().await
}
