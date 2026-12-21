use super::*;
use noise_relay::client::{
    Login,
    playback::Av1Receiver,
    publish::{Av1Publisher, VideoColor, VideoFormat},
};

// The test owns its fresh host identity. Open the same private, pinned local
// worker endpoint used by the rendition service without launching an encoder.
async fn rendition_worker(
    host: &Host,
    owner: &str,
    generation: &Value,
    size: [u16; 2],
) -> Result<(Client, Value)> {
    let port: u16 = std::fs::read_to_string(host.dir.join("admin.port"))?
        .trim()
        .parse()?;
    let local = Client::connect_with(
        ([127, 0, 0, 1], port).into(),
        host.fingerprint(),
        transport::NativeTransport::Udp,
    )
    .await?;
    let key = ring::hmac::Key::new(
        ring::hmac::HMAC_SHA256,
        &std::fs::read(host.dir.join("private.der"))?,
    );
    let operator =
        URL_SAFE_NO_PAD.encode(ring::hmac::sign(&key, b"Noise local operator v1").as_ref());
    let response=local.call(Some(owner),"media",json!({"channel":accounts::GENERAL_VOICE,
        "role":{"kind":"video","codec":"av1","track":238,"format":{"width":160,"height":90,"fps":15,"color":"sdr"}},
        "worker":{"operator":operator,"source":21,"generation":generation,"input_size":size}})).await?;
    Ok((local, response))
}

#[tokio::test]
async fn original_session_changes_geometry_without_replacing_the_share() -> Result<()> {
    bounded(check_source_resize()).await
}

async fn check_source_resize() -> Result<()> {
    let (_dir, host, client, owner) = owned_host(None).await?;
    let (friend, _) = new_member(&host, &client, &owner, "Receiver").await?;
    let login = |session: String| -> Result<Login> {
        Ok(Login {
            address: host.addr.to_string(),
            pin: noise_relay::invite::format_pin(&host.fingerprint()),
            session,
            invite_hash: String::new(),
            transport: transport::NativeTransport::configured()?,
        })
    };
    let source = login(owner.clone())?;
    let viewer = login(friend.clone())?;
    let channel = accounts::GENERAL_VOICE;
    let track = 21;
    let initial = VideoFormat {
        width: 320,
        height: 180,
        fps: 30,
        color: VideoColor::Sdr,
    };
    let resized = VideoFormat {
        width: 256,
        height: 192,
        ..initial
    };
    let publisher = Av1Publisher::join(&source, channel, track, initial, true).await?;
    let current = || async {
        let presence = ok(client
            .call(Some(&friend), "presence", json!({"channel":channel}))
            .await?);
        Ok::<_, anyhow::Error>(
            presence["tracks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["track"] == track)
                .unwrap()
                .clone(),
        )
    };
    let original = current().await?;
    let request = |format| json!({"channel":channel,"source":{"track":track,"generation":original["generation"]}, "format":format});
    denied(
        &client
            .call(Some(&friend), "video_format", request(resized))
            .await?,
        "forbidden",
    );
    ok(client
        .call(
            Some(&owner),
            "account",
            json!({"op":"upgrade","username":"resizer","password":PASSWORD}),
        )
        .await?);
    let other = ok(client
        .call(
            None,
            "account",
            json!({"op":"sign_in","username":"resizer","password":PASSWORD}),
        )
        .await?);
    denied(
        &client
            .call(
                Some(other["token"].as_str().unwrap()),
                "video_format",
                request(resized),
            )
            .await?,
        "forbidden",
    );
    // A new frame rate is a format update too (rc.3 F-01); the colour is not.
    for format in [
        VideoFormat {
            color: VideoColor::Hdr,
            ..resized
        },
        VideoFormat {
            width: 255,
            ..resized
        },
        VideoFormat {
            height: 4096,
            ..resized
        },
    ] {
        denied(
            &client
                .call(Some(&owner), "video_format", request(format))
                .await?,
            "invalid_input:format",
        );
    }
    assert_eq!(current().await?["format"], json!(initial));
    let (derived, reply) =
        rendition_worker(&host, &owner, &original["generation"], [320, 180]).await?;
    ok(reply);
    let mut watching = Av1Receiver::watch(&viewer, channel, track).await?;
    let first = &include_bytes!("../../src/rendition/probe.ivf")[44..];
    let next = &include_bytes!("../../src/native_video/decoder/resize/sdr-256x192.ivf")[44..];
    publisher
        .send_frame(0, 0, true, first, Instant::now() + WAIT)
        .await?;
    assert_eq!(
        timeout(WAIT, watching.next_unit()).await??.payload.as_ref(),
        first
    );
    publisher.update_format(resized).await?;
    expect_closed(&derived, 0).await;
    let (_, stale_worker) =
        rendition_worker(&host, &owner, &original["generation"], [320, 180]).await?;
    denied(&stale_worker, "invalid_input:source_unavailable");
    let (rebuilt, reply) =
        rendition_worker(&host, &owner, &original["generation"], [256, 192]).await?;
    ok(reply);
    publisher.update_format(resized).await?; // retry after a lost acknowledgement
    assert!(
        rebuilt.conn.close_reason().is_none(),
        "idempotent resize closed the replacement rendition"
    );
    let now = current().await?;
    assert_eq!(now["generation"], original["generation"]);
    assert_eq!(now["format"], json!(resized));
    // A quality change to another frame rate keeps the publication.
    assert!(publisher.fps_updates, "the host takes a new frame rate");
    let faster = VideoFormat { fps: 60, ..resized };
    publisher.update_format(faster).await?;
    let now = current().await?;
    assert_eq!(now["generation"], original["generation"]);
    assert_eq!(now["format"], json!(faster));
    publisher.update_format(resized).await?;
    let mut late = Av1Receiver::watch(&viewer, channel, track).await?;
    assert_eq!((late.format.width, late.format.height), (256, 192));
    publisher
        .send_frame(1, 3000, true, next, Instant::now() + WAIT)
        .await?;
    for receiver in [&mut watching, &mut late] {
        let delivered = timeout(WAIT, receiver.next_unit()).await??;
        let seq = noise_relay::av1::SequenceHeader::find(&delivered.payload).unwrap()?;
        assert_eq!((seq.max_width, seq.max_height), (256, 192));
        assert_eq!(delivered.rtp_time, 3000);
    }
    publisher.connection.close(0u8.into(), b"source finished");
    expect_closed(&rebuilt, 0).await;
    for receiver in [&mut watching, &mut late] {
        let error = timeout(WAIT, receiver.next_unit()).await?.unwrap_err();
        assert!(format!("{error:#}").contains("source ended"));
    }
    let again = Av1Publisher::join(&source, channel, track, initial, true).await?;
    denied(
        &client
            .call(Some(&owner), "video_format", request(resized))
            .await?,
        "invalid_input:source_unavailable",
    );
    assert!(publisher.update_format(resized).await.is_err());
    drop(again);
    client.close();
    host.stop().await
}

// The first rendition keyframe waits for the host's background capability
// probe (cold `scale_cuda` PTX JIT takes ~12-14 s on an RTX 5090 before
// NVIDIA warms ComputeCache) as well as initial encoder startup.
const RENDITION_STARTUP_WAIT: Duration = Duration::from_secs(65);

async fn next_key_at_size(
    receiver: &mut Av1Receiver,
    size: (u32, u32),
    limit: Duration,
) -> Result<noise_relay::av1::order::Unit> {
    timeout(limit, async {
        loop {
            let unit = receiver.next_unit().await?;
            if unit.keyframe
                && let Some(header) = noise_relay::av1::SequenceHeader::find(&unit.payload)
                && {
                    let h = header?;
                    (h.max_width, h.max_height) == size
                }
            {
                return Ok(unit);
            }
        }
    })
    .await
    .context("did not receive rendition keyframe at expected size")?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires NOISE_RENDITION_FFMPEG and an AV1 NVENC device"]
async fn existing_lower_viewer_receives_resized_rendition_on_same_publication() -> Result<()> {
    bounded(check_rendition_resize()).await
}

async fn check_rendition_resize() -> Result<()> {
    ensure!(
        std::env::var_os("NOISE_RENDITION_FFMPEG").is_some(),
        "select FFmpeg for the test host"
    );
    let (_dir, host, client, owner) = owned_host(None).await?;
    let (friend, _) = new_member(&host, &client, &owner, "RenditionViewer").await?;
    let login = |session: String| -> Result<Login> {
        Ok(Login {
            address: host.addr.to_string(),
            pin: noise_relay::invite::format_pin(&host.fingerprint()),
            session,
            invite_hash: String::new(),
            transport: transport::NativeTransport::configured()?,
        })
    };
    let source = login(owner)?;
    let viewer = login(friend.clone())?;
    let channel = accounts::GENERAL_VOICE;
    let initial = VideoFormat {
        width: 320,
        height: 180,
        fps: 30,
        color: VideoColor::Sdr,
    };
    let resized = VideoFormat {
        width: 256,
        height: 192,
        ..initial
    };
    let publisher = Av1Publisher::join(&source, channel, 21, initial, true).await?;
    let spec = json!({"channel":channel,"source":21,"height":144,"fps":15,"kbps":1500});
    let profile = ok(client
        .call(Some(&friend), "rendition", spec.clone())
        .await?);
    let track = profile["track"].as_u64().context("missing derived track")? as u8;
    let presence = || async {
        let result = ok(client
            .call(Some(&friend), "presence", json!({"channel":channel}))
            .await?);
        result["tracks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["track"] == track)
            .cloned()
            .context("missing derived publication")
    };
    let generation = presence().await?["generation"]
        .as_u64()
        .context("missing publication generation")?;
    let mut lower = Av1Receiver::watch(&viewer, channel, track).await?;
    let (phase, input) = tokio::sync::watch::channel(false);
    let send = async {
        let mut clock = tokio::time::interval(Duration::from_millis(33));
        for seq in 0..3000u32 {
            clock.tick().await;
            let sample = if *input.borrow() {
                &include_bytes!("../../src/native_video/decoder/resize/sdr-256x192.ivf")[44..]
            } else {
                &include_bytes!("../../src/rendition/probe.ivf")[44..]
            };
            publisher
                .send_frame(seq as u8, seq * 3000, true, sample, Instant::now() + WAIT)
                .await?;
        }
        anyhow::bail!("timed out sending generated source frames")
    };
    let verify = async {
        let first = next_key_at_size(&mut lower, (256, 144), RENDITION_STARTUP_WAIT).await?;
        publisher.update_format(resized).await?;
        let starting = ok(client
            .call(Some(&friend), "rendition", spec.clone())
            .await?);
        assert_eq!(starting["status"], "starting");
        assert_eq!(starting["track"], track);
        // Old frames already in flight must not break the retained viewer.
        tokio::time::sleep(Duration::from_millis(100)).await;
        phase.send_replace(true);
        let second = next_key_at_size(&mut lower, (192, 144), WAIT).await?;
        assert!(second.rtp_time > first.rtp_time);
        assert_ne!(first.sequence, second.sequence);
        let after = presence().await?;
        assert_eq!(after["generation"], generation);
        assert_eq!(after["format"]["width"], 192);
        let mut late = Av1Receiver::watch(&viewer, channel, track).await?;
        assert_eq!((late.format.width, late.format.height), (192, 144));
        let third = next_key_at_size(&mut late, (192, 144), WAIT).await?;
        assert!(third.rtp_time > second.rtp_time);
        let again = ok(client
            .call(Some(&friend), "rendition", spec.clone())
            .await?);
        assert_eq!(again["status"], "ready");
        assert_eq!(again["track"], track);
        // Two immediate geometry changes can return to the same dimensions before
        // another source frame arrives. The same receiver must reacquire.
        publisher.update_format(initial).await?;
        publisher.update_format(resized).await?;
        loop {
            if next_key_at_size(&mut lower, (192, 144), WAIT)
                .await?
                .rtp_time
                > third.rtp_time
            {
                break;
            }
        }
        publisher
            .update_format(VideoFormat {
                width: 160,
                height: 100,
                ..initial
            })
            .await?;
        denied(
            &client.call(Some(&friend), "rendition", spec).await?,
            "invalid_input:rendition",
        );
        timeout(WAIT, async { while lower.next_unit().await.is_ok() {} }).await?;
        assert!(publisher.connection.close_reason().is_none());
        eprintln!(
            "rendition track={track} retained=true keyframes=256x144@{},192x144@{},192x144@{} impossible_tier_closed=true",
            first.rtp_time, second.rtp_time, third.rtp_time
        );
        Ok(())
    };
    tokio::select! { result = send => result, result = verify => result }?;
    drop(publisher);
    client.close();
    host.stop().await
}
