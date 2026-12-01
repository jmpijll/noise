use super::*;
use noise_relay::client::{
    Login,
    playback::Av1Receiver,
    publish::{Av1Publisher, VideoColor, VideoFormat},
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn viewer_recovers_then_ends_with_original_source() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_token) = owned_host(None).await?;
        let (viewer_token, _) = new_member(&host, &owner, &owner_token, "Receiver").await?;
        let login = |session| Login {
            address: host.addr.to_string(),
            pin: noise_relay::invite::format_pin(&host.fingerprint()),
            session,
            invite_hash: String::new(),
            transport: transport::NativeTransport::configured().unwrap(),
        };
        let source = login(owner_token);
        let viewer = login(viewer_token);
        let channel = accounts::GENERAL_VOICE;
        let format = VideoFormat { width: 320, height: 180, fps: 30, color: VideoColor::Sdr };
        let track = 21;
        assert!(Av1Receiver::watch(&viewer, channel, track).await.is_err());
        let publisher = Av1Publisher::join(&source, channel, track, format, true).await?;
        use noise_relay::client::playback::{PlaybackCatalog, NativeVideoReceiver};
        let selected = PlaybackCatalog::fetch(&viewer, channel).await?.video_publication(track)?;
        let mut receiver = Av1Receiver::watch(&viewer, channel, track).await?;
        assert_eq!(receiver.format.width, format.width);
        timeout(WAIT, control::next_keyframe(&publisher.connection)).await??;
        let payload = &include_bytes!("../../src/rendition/probe.ivf")[44..];
        let send = |seq, rtp| publisher.send_frame(seq, rtp, true, payload, Instant::now()+WAIT);
        let (sent, received) = tokio::join!(send(0, 0), timeout(WAIT, receiver.next_unit()));
        sent?;
        assert_eq!(received??.payload.as_ref(), payload);
        receiver.reset_decoder();
        let reply = async {
            timeout(WAIT, control::next_keyframe(&publisher.connection)).await??;
            send(8, 24_000).await
        };
        let (sent, received) = tokio::join!(reply, timeout(WAIT, receiver.next_unit()));
        sent?;
        assert_eq!(received??.rtp_time, 24_000);
        publisher.connection.close(0u8.into(), b"stop sharing");
        let error = timeout(WAIT, receiver.next_unit()).await?.unwrap_err();
        assert!(matches!(error.downcast_ref::<quinn::ConnectionError>(),
            Some(quinn::ConnectionError::ApplicationClosed(close)) if close.reason == b"source ended"[..]),
            "unexpected end of watch: {error:#}");
        let second = Av1Publisher::join(&viewer, channel, track, format, true).await?;
        assert!(receiver.next_unit().await.is_err(), "old watch followed a reused track");
        assert!(NativeVideoReceiver::watch_publication(&source, channel, selected).await.is_err(),
            "opening a stale selection followed the replacement publisher");
        let replacement = PlaybackCatalog::fetch(&source, channel).await?.video_publication(track)?;
        let mut next = NativeVideoReceiver::watch_publication(&source, channel, replacement).await?;
        let (sent, received) = tokio::join!(
            second.send_frame(0, 0, true, payload, Instant::now()+WAIT),
            timeout(WAIT, next.next_unit())
        );
        sent?;
        assert_eq!(received??.sequence, 0);
        owner.close();
        host.stop().await
    }).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn metadata_free_vp8_watch_keeps_first_keyframe_and_recovers() -> Result<()> {
    use noise_relay::{
        client::{playback::NativeVideoReceiver, publish::member_request},
        rtc::media,
    };
    bounded(async {
        let (_temp, host, owner, owner_token) = owned_host(None).await?;
        let (viewer_token, _) = new_member(&host, &owner, &owner_token, "VP8 Viewer").await?;
        let viewer = Login {
            address: host.addr.to_string(),
            pin: noise_relay::invite::format_pin(&host.fingerprint()),
            invite_hash: String::new(),
            session: viewer_token,
            transport: transport::NativeTransport::configured()?,
        };
        let (_ep, conn) = noise_relay::client::connect_with(
            &viewer.address,
            host.fingerprint(),
            viewer.transport,
        )
        .await?;
        let channel = accounts::GENERAL_VOICE;
        let track = 77;
        member_request(
            &conn,
            &owner_token,
            "media",
            json!({"channel":channel,"role":{"kind":"video","track":track,"codec":"vp8"}}),
        )
        .await?;
        let ivf = include_bytes!("../../src/native_video/decoder/vp8.ivf");
        let keylen = u32::from_le_bytes(ivf[32..36].try_into()?) as usize;
        let key = &ivf[44..44 + keylen];
        let delta = &ivf[44 + keylen + 12..];
        let send = |seq, rtp, is_key, payload| {
            let packet = media::encode_video(track, seq, rtp, is_key, payload).unwrap();
            noise_relay::frame::send_video(&conn, packet, Instant::now() + WAIT)
        };
        let first = async {
            control::next_keyframe(&conn).await?;
            send(253, 0, true, key).await
        };
        let (opened, sent) =
            tokio::join!(NativeVideoReceiver::watch(&viewer, channel, track), first);
        sent?;
        let mut receiver = opened?;
        assert_eq!(receiver.size(), (320, 180));
        assert!(receiver.declared_format.is_none());
        assert_eq!(receiver.codec, media::Codec::Vp8);
        assert!(receiver.color() == VideoColor::Sdr);
        assert_eq!(receiver.next_unit().await?.payload.as_ref(), key);
        send(255, 6000, false, delta).await?;
        send(254, 3000, false, delta).await?;
        assert_eq!(receiver.next_unit().await?.rtp_time, 3000);
        assert_eq!(receiver.next_unit().await?.rtp_time, 6000);
        receiver.reset_decoder();
        let recover = async {
            send(0, 9000, false, delta).await?;
            control::next_keyframe(&conn).await?;
            send(1, 12000, true, key).await
        };
        let (resumed, sent) = tokio::join!(receiver.next_unit(), recover);
        sent?;
        assert_eq!(resumed?.rtp_time, 12000);
        // A legacy watch reads and retains its first keyframe to discover the
        // format. If the source ends before first playback, report departure.
        let joining = async {
            control::next_keyframe(&conn).await?;
            send(2, 15000, true, key).await
        };
        let (second, sent) =
            tokio::join!(NativeVideoReceiver::watch(&viewer, channel, track), joining);
        sent?;
        let mut second = second?;
        // A rejected codec choice also triggers a host keyframe request at
        // admission. Do this after the legitimate watch has acquired its picture.
        assert!(Av1Receiver::watch(&viewer, channel, track).await.is_err());
        conn.close(0u8.into(), b"stop video");
        _ep.wait_idle().await;
        let ended = second
            .next_unit()
            .await
            .expect_err("replayed cached picture after source departure");
        assert!(
            matches!(ended.downcast_ref::<quinn::ConnectionError>(),
            Some(quinn::ConnectionError::ApplicationClosed(close))
            if close.error_code == 0u8.into() && close.reason == b"source ended"[..]),
            "wrong departure reason: {ended}"
        );
        owner.close();
        host.stop().await
    })
    .await
}

#[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires AV1/P016 NVDEC and a Windows SDR presentation adapter"]
async fn same_publication_av1_resize_reaches_sdr_and_hdr_tiles() -> Result<()> {
    use noise_relay::client::playback::NativeVideoReceiver;
    use noise_relay::native_video::decoder::{PresentationConfig, PresentationSink, Slot};
    bounded(async {
        let (_state, host, owner, token) = owned_host(None).await?;
        let (viewer_token, _) = new_member(&host, &owner, &token, "Resize viewer").await?;
        let login = |session| -> Result<Login> {
            Ok(Login {
                address: host.addr.to_string(),
                pin: noise_relay::invite::format_pin(&host.fingerprint()),
                invite_hash: String::new(),
                session,
                transport: transport::NativeTransport::configured()?,
            })
        };
        let source = login(token)?;
        let viewer = login(viewer_token)?;
        let channel = accounts::GENERAL_VOICE;
        let mut sink = PresentationSink::open_playback(
            PresentationConfig {
                tile_size: (320, 180),
                ..Default::default()
            },
            [VideoColor::Sdr, VideoColor::Hdr],
        )?;
        let (_stop, stopped) = tokio::sync::watch::channel(false);
        for (track, color, slot, wide, square) in [
            (
                21,
                VideoColor::Sdr,
                Slot::Left,
                &include_bytes!("../../src/rendition/probe.ivf")[44..],
                &include_bytes!("../../src/native_video/decoder/resize/sdr-256x192.ivf")[44..],
            ),
            (
                22,
                VideoColor::Hdr,
                Slot::Right,
                &include_bytes!("../../src/native_video/decoder/resize/pq-320x180.ivf")[44..],
                &include_bytes!("../../src/native_video/decoder/resize/pq-256x192.ivf")[44..],
            ),
        ] {
            // The subscriber can join between advertisement and the next IDR.
            // Re-advertising a size change keeps this same live source and watch.
            let format = VideoFormat {
                width: 320,
                height: 180,
                fps: 30,
                color,
            };
            let publisher = Av1Publisher::join(&source, channel, track, format, true).await?;
            let receiver = NativeVideoReceiver::watch(&viewer, channel, track).await?;
            let decoder = tokio::spawn(receiver.present(sink.take_tap(slot)?, stopped.clone()));
            timeout(WAIT, control::next_keyframe(&publisher.connection)).await??;
            for (seq, unit) in [square, wide, square].into_iter().enumerate() {
                let (width, height) = if seq == 1 { (320, 180) } else { (256, 192) };
                publisher
                    .update_format(VideoFormat {
                        width,
                        height,
                        ..format
                    })
                    .await?;
                publisher
                    .send_frame(
                        seq as u8,
                        seq as u32 * 3000,
                        true,
                        unit,
                        Instant::now() + WAIT,
                    )
                    .await?;
                sleep(Duration::from_millis(125)).await;
            }
            publisher.connection.close(0u8.into(), b"stop sharing");
            assert_eq!(timeout(WAIT, decoder).await???, 3, "track {track}");
        }
        let report = sink.finish()?;
        assert!(report.successful_presents > 0);
        for slot in report.slots {
            assert_eq!(slot.submitted_from_decoder, 3);
            assert_eq!(slot.coded_size, Some((320, 180)));
            assert_eq!(slot.presented_updates, 3);
            eprintln!(
                "{} updates presented on {} tile",
                slot.presented_updates, slot.slot
            );
        }
        owner.close();
        host.stop().await
    })
    .await
}
