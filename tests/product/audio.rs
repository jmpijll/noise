use super::*;
use noise_relay::{
    client::{
        Login,
        audio::{FRAMES, Listener, Publisher, Source},
    },
    invite,
};

#[tokio::test]
async fn rejoining_the_same_live_microphone_discards_queued_audio_from_its_previous_subscription()
-> Result<()> {
    bounded(async {
        let (_dir, host, control, owner) = owned_host(None).await?;
        let (guest, _) = new_member(&host, &control, &owner, "Listener").await?;
        let login = |session| -> Result<Login> {
            Ok(Login {
                address: host.addr.to_string(),
                pin: invite::format_pin(&host.fingerprint()),
                session,
                invite_hash: String::new(),
                transport: transport::NativeTransport::configured()?,
            })
        };
        let mut microphone = Publisher::open(&login(owner)?, 2, 4, Source::Microphone).await?;
        let mut listener = Listener::open_focused(&login(guest)?, 2, &[4], None).await?;
        let tone = (0..FRAMES)
            .map(|i| (6000.0 * (1000. * std::f64::consts::TAU * i as f64 / 48_000.).sin()) as i16)
            .collect::<Vec<_>>();
        for i in 0..12 {
            microphone.send((i * FRAMES) as u64, &tone)?;
        }
        timeout(WAIT, listener.receive()).await??;
        // The original route's reader keeps collecting packets while the app
        // is preparing its next selection. No new audio is sent during the switch.
        listener.select_focus(&[], None).await?;
        listener.select_focus(&[4], None).await?;
        while let Ok(result) = timeout(Duration::from_millis(30), listener.receive()).await {
            result?;
        }
        let render = |listener: &mut Listener| {
            listener
                .mixer
                .render(std::time::Instant::now() + Duration::from_millis(25))
        };
        for _ in 0..12 {
            assert!(
                render(&mut listener)?.iter().all(|&s| s == 0),
                "old microphone audio replayed after rejoin"
            );
        }
        let mut audible = false;
        for i in 12..18 {
            microphone.send((i * FRAMES) as u64, &tone)?;
            timeout(WAIT, listener.receive()).await??;
            audible |= render(&mut listener)?
                .iter()
                .any(|s| s.unsigned_abs() > 300);
        }
        assert!(audible, "new subscription never played fresh audio");
        drop((listener, microphone));
        host.stop().await
    })
    .await
}

#[tokio::test]
async fn signed_in_focus_selects_stereo_preserves_mics_and_rejects_reused_tracks() -> Result<()> {
    use noise_relay::client::playback::{AudioWatch, PlaybackCatalog};
    use noise_relay::client::publish::{Av1Publisher, VideoColor, VideoFormat};
    bounded(async {
        let (_dir, host, control, owner) = owned_host(Some(6000)).await?;
        let (friend, _) = new_member(&host, &control, &owner, "Source B").await?;
        let (view, viewer_id) = new_member(&host, &control, &owner, "Listener").await?;
        let login = |session: String| -> Result<Login> {
            Ok(Login {
                address: host.addr.to_string(),
                pin: invite::format_pin(&host.fingerprint()),
                invite_hash: String::new(),
                session,
                transport: transport::NativeTransport::configured()?,
            })
        };
        let (a, b, v) = (login(owner.clone())?, login(friend)?, login(view)?);
        let video = |track| json!({"kind":"video","codec":"av1","track":track});
        let video_a = media(&host, &owner, 2, video(21)).await?;
        let format = VideoFormat {
            width: 640,
            height: 360,
            fps: 30,
            color: VideoColor::Sdr,
        };
        let video_b = Av1Publisher::join(&b, 2, 22, format, false).await?;
        let parent = video_b
            .publication()
            .expect("host must issue a video generation");
        assert!(Publisher::open_game(&a, 2, 7, parent).await.is_err());
        assert!(
            Publisher::open_game(
                &b,
                2,
                7,
                noise_relay::client::playback::Publication {
                    generation: parent.generation ^ 1,
                    ..parent
                }
            )
            .await
            .is_err()
        );
        let mut mic = Publisher::open(&a, 2, 4, Source::Microphone).await?;
        let mut first = Publisher::open(&a, 2, 6, Source::Game { video_track: 21 }).await?;
        let mut second = Publisher::open_game(&b, 2, 7, parent).await?;
        let wanted = PlaybackCatalog::fetch(&v, 2)
            .await?
            .audio_watches(&[4], Some(21))?;
        let mut listener = Listener::open_focused(&v, 2, &[], None).await?;
        let change = listener.prepare_focus(&[4], Some(21)).await?;
        assert!(change.matches(&wanted));
        assert!(
            !change.matches(&[wanted[0], wanted[0]]),
            "an unrelated source passed the exact desktop selection check"
        );
        listener.apply_focus(change)?;
        assert_eq!(
            control::video_target(&video_a.conn, 3000).await?,
            0,
            "audio-only selection charged a video subscription"
        );
        assert_eq!(control::video_target(&video_b.connection, 3000).await?, 0);
        let old = PlaybackCatalog::fetch(&v, 2)
            .await?
            .audio_watches(&[], Some(22))?[0];
        let role = |source| json!({"kind":"listen","source":source});
        let bound = media(&host, &v.session, 2, role(old)).await?;
        assert!(
            control::subscribe(&bound.conn, &[21]).await.is_err(),
            "immutable audio lane accepted video subscription"
        );
        let AudioWatch::Game { audio, .. } = old else {
            panic!("missing game association")
        };
        let mismatched = AudioWatch::Game {
            audio,
            video: match PlaybackCatalog::fetch(&v, 2)
                .await?
                .audio_watches(&[], Some(21))?[0]
            {
                AudioWatch::Game { video, .. } => video,
                _ => unreachable!(),
            },
        };
        let (_, foreign) = join_media(&host, Some(&v.session), 2, role(mismatched)).await?;
        denied(&foreign, "invalid_input:audio_source");

        // Distinct frequencies in each stereo channel identify the actual
        // decoded game. A 500 Hz mic continues across successful and rejected changes.
        let tone = |n: usize, hz: f64| {
            (4200.0 * (std::f64::consts::TAU * hz * n as f64 / 48000.0).sin()) as i16
        };
        let energy = |pcm: &[i16], channel: usize, hz: f64| {
            let (mut a, mut b) = (0.0, 0.0);
            for (i, &s) in pcm.iter().skip(channel).step_by(2).enumerate() {
                let (sin, cos) = (std::f64::consts::TAU * hz * i as f64 / 48000.0).sin_cos();
                a += sin * f64::from(s);
                b += cos * f64::from(s);
            }
            a.hypot(b)
        };
        for (phase, focus) in [21, 22, 22].into_iter().enumerate() {
            if phase == 1 {
                video_b
                    .update_format(VideoFormat {
                        width: 1280,
                        height: 720,
                        ..format
                    })
                    .await?;
                listener.select_focus(&[4], Some(22)).await?;
            }
            if phase == 2 {
                assert!(listener.select_focus(&[6], Some(21)).await.is_err());
                assert!(listener.select_focus(&[4], Some(99)).await.is_err());
            }
            let mut pcm = Vec::new();
            for i in 0..14 {
                let start = (phase * 14 + i) * FRAMES;
                let stereo = |l, r| {
                    (start..start + FRAMES)
                        .flat_map(|n| [tone(n, l), tone(n, r)])
                        .collect::<Vec<_>>()
                };
                first.send(start as u64, &stereo(900., 1900.))?;
                second.send(start as u64, &stereo(1300., 2300.))?;
                mic.send(
                    start as u64,
                    &(start..start + FRAMES)
                        .map(|n| tone(n, 500.))
                        .collect::<Vec<_>>(),
                )?;
                timeout(WAIT, listener.receive()).await??;
                timeout(WAIT, listener.receive()).await??;
                let frame = listener
                    .mixer
                    .render(std::time::Instant::now() + Duration::from_millis(20))?;
                if i >= 4 {
                    pcm.extend(frame);
                }
            }
            let voice = energy(&pcm, 0, 500.);
            assert!(voice > 500_000.);
            let (l, r, other) = if focus == 21 {
                (900., 1900., 1300.)
            } else {
                (1300., 2300., 900.)
            };
            assert!(energy(&pcm, 0, l) > voice * 0.3 && energy(&pcm, 1, r) > voice * 0.3);
            assert!(energy(&pcm, 0, other) < voice * 0.1 && energy(&pcm, 1, l) < voice * 0.1);
        }
        // End the focused video and immediately reuse its numeric track in the same session.
        // The microphone stays live. The old game publisher and watch must both end.
        video_b.connection.close(0u8.into(), b"end share");
        expect_closed(&bound, 0).await;
        timeout(WAIT, listener.receive()).await??;
        let replacement = media(&host, &b.session, 2, video(22)).await?;
        timeout(WAIT, async {
            while !second.disconnected() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        assert!(!second.game_active()?);
        assert!(Publisher::open_game(&b, 2, 7, parent).await.is_err());
        assert!(
            PlaybackCatalog::fetch(&v, 2)
                .await?
                .audio_watches(&[], Some(22))?
                .is_empty()
        );
        let (_, stale) = join_media(&host, Some(&v.session), 2, role(old)).await?;
        denied(&stale, "invalid_input:source_unavailable");
        assert!(
            second
                .send(42 * FRAMES as u64, &vec![3000; FRAMES * 2])
                .is_err()
        );
        assert!(
            timeout(Duration::from_millis(80), listener.receive())
                .await
                .is_err()
        );
        mic.send(42 * FRAMES as u64, &vec![2000; FRAMES])?;
        timeout(WAIT, listener.receive()).await??;
        ok(product::local_admin(
            &host.dir,
            json!({"op":"revoke_sessions","member_id":viewer_id}),
        )
        .await?);
        assert!(
            timeout(WAIT, listener.receive()).await?.is_err(),
            "revoked listener remained active"
        );
        assert!(listener.select_focus(&[4], None).await.is_err());
        drop((replacement, video_a, first, second, mic, listener));
        host.stop().await
    })
    .await
}

#[tokio::test]
async fn silent_share_focus_cannot_inherit_a_replacement_when_microphones_change() -> Result<()> {
    use noise_relay::client::playback::PlaybackCatalog;
    bounded(async {
        let (_dir, host, control, owner) = owned_host(None).await?;
        let (guest, _) = new_member(&host, &control, &owner, "Listener").await?;
        let login = |session| -> Result<Login> {
            Ok(Login {
                address: host.addr.to_string(),
                pin: invite::format_pin(&host.fingerprint()),
                session,
                invite_hash: String::new(),
                transport: transport::NativeTransport::configured()?,
            })
        };
        let sender = login(owner)?;
        let viewer = login(guest)?;
        let video_role = json!({"kind":"video","codec":"av1","track":21});
        let original = media(&host, &sender.session, 2, video_role.clone()).await?;
        let mut listener = Listener::open_focused(&viewer, 2, &[], Some(21)).await?;
        original.close();
        timeout(WAIT, async {
            while PlaybackCatalog::fetch(&viewer, 2)
                .await?
                .video_publication(21)
                .is_ok()
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        let replacement = media(&host, &sender.session, 2, video_role).await?;
        let mic = Publisher::open(&sender, 2, 4, Source::Microphone).await?;
        let mut new_game = Publisher::open(&sender, 2, 6, Source::Game { video_track: 21 }).await?;
        listener.select_focus(&[4], Some(21)).await?;
        let pcm = vec![2000; FRAMES * 2];
        new_game.send(0, &pcm)?;
        assert!(
            timeout(Duration::from_millis(80), listener.receive())
                .await
                .is_err(),
            "changing microphones admitted game audio from the replacement video"
        );
        listener.select_focus(&[4], None).await?;
        drop(mic);
        timeout(WAIT, listener.receive()).await??;
        // A microphone that has ended must not block an explicit new video choice.
        listener.select_focus(&[4], Some(21)).await?;
        new_game.send(FRAMES as u64, &pcm)?;
        timeout(WAIT, listener.receive()).await??;
        drop((listener, replacement, new_game));
        host.stop().await
    })
    .await
}

#[tokio::test]
async fn focused_private_listener_ends_when_its_channel_grant_is_removed() -> Result<()> {
    bounded(async {
        let (_dir, host, control, owner) = owned_host(None).await?;
        let (viewer, member) = new_member(&host, &control, &owner, "Private listener").await?;
        let (sender, sender_id) = new_member(&host, &control, &owner, "Private sender").await?;
        let account = |command: Value| control.call(Some(&owner), "account", command);
        let channel = ok(account(
            json!({"op":"create_channel","kind":"voice","name":"Private listening","private":true}),
        )
        .await?)["channel_id"]
            .as_i64()
            .unwrap();
        let role = ok(account(json!({"op":"create_role","name":"Listening"})).await?)["role_id"]
            .as_i64()
            .unwrap();
        ok(account(json!({"op":"set_channel_overrides","channel_id":channel,"target_type":"role","target_id":role,"allow":["view_channels"],"deny":[]})).await?);
        for id in [member, sender_id] {
            ok(account(json!({"op":"assign_role","role_id":role,"member_id":id})).await?);
        }
        let login = Login {
            address: host.addr.to_string(),
            pin: invite::format_pin(&host.fingerprint()),
            invite_hash: String::new(),
            session: viewer,
            transport: transport::NativeTransport::configured()?,
        };
        let mut mic = Publisher::open(
            &Login {
                session: sender,
                ..login.clone()
            },
            channel,
            4,
            Source::Microphone,
        )
        .await?;
        let mut listener = Listener::open_focused(&login, channel, &[4], None).await?;
        let tone = (0..FRAMES)
            .map(|i| (6000. * (1000. * std::f64::consts::TAU * i as f64 / 48000.).sin()) as i16)
            .collect::<Vec<_>>();
        for i in 0..8 {
            mic.send((i * FRAMES) as u64, &tone)?;
            timeout(WAIT, listener.receive()).await??;
        }
        let render = |listener: &mut Listener| {
            listener
                .mixer
                .render(std::time::Instant::now() + Duration::from_millis(25))
        };
        assert!(
            render(&mut listener)?
                .iter()
                .any(|s| s.unsigned_abs() > 300)
        );
        ok(account(json!({"op":"unassign_role","member_id":member,"role_id":role})).await?);
        assert!(timeout(WAIT, listener.receive()).await?.is_err());
        assert!(
            render(&mut listener)?.iter().all(|&s| s == 0),
            "buffered microphone replayed after confirmed channel revocation"
        );
        assert!(listener.select_focus(&[4], None).await.is_err());
        assert!(!mic.disconnected());
        drop((mic, listener));
        host.stop().await
    })
    .await
}

/// Same signed-in transport, encoder and mixer as native mic/game/listen. Exercise it with generated PCM.
#[tokio::test]
async fn signed_in_audio_sends_stereo_and_mono_and_switches_without_opening_devices() -> Result<()>
{
    bounded(async {
        let (_temp, host, control, token) = owned_host(None).await?;
        let (friend, _) = new_member(&host, &control, &token, "Friend").await?;
        let login = |session: String| Login {
            address: host.addr.to_string(),
            pin: invite::format_pin(&host.fingerprint()),
            session,
            invite_hash: String::new(),
            transport: transport::NativeTransport::configured().unwrap(),
        };
        let a = login(token);
        let b = login(friend);
        let _video = media(
            &host,
            &a.session,
            2,
            json!({"kind":"video","track":21,"codec":"av1"}),
        )
        .await?;
        let mut mic = Publisher::open(&a, 2, 4, Source::Microphone).await?;
        let mut game = Publisher::open(&a, 2, 6, Source::Game { video_track: 21 }).await?;
        let mut watcher = Listener::open(&b, 2, &[4, 6]).await?;
        let energy = |pcm: &[i16], channel: usize, hz: f64| {
            let (mut sin, mut cos) = (0., 0.);
            for (i, s) in pcm.iter().skip(channel).step_by(2).enumerate() {
                let phase = std::f64::consts::TAU * hz * i as f64 / 48000.;
                sin += phase.sin() * f64::from(*s);
                cos += phase.cos() * f64::from(*s);
            }
            sin.hypot(cos)
        };
        for selected in [true, false] {
            if !selected {
                watcher.select(&[4]).await?;
            }
            let mut decoded = Vec::new();
            for i in 0..18 {
                let pos = (i + if selected { 0 } else { 18 }) * FRAMES;
                let sine = |s: usize, hz: f64| {
                    (5000. * (std::f64::consts::TAU * hz * (s + pos) as f64 / 48000.).sin()) as i16
                };
                let mono = (0..FRAMES).map(|s| sine(s, 500.)).collect::<Vec<_>>();
                let stereo = (0..FRAMES)
                    .flat_map(|s| [sine(s, 1000.), sine(s, 2000.)])
                    .collect::<Vec<_>>();
                mic.send(pos as u64, &mono)?;
                game.send(pos as u64, &stereo)?;
                watcher.receive().await?;
                if selected {
                    watcher.receive().await?;
                }
                let samples = watcher
                    .mixer
                    .render(std::time::Instant::now() + Duration::from_millis(20))?;
                if i > 4 {
                    decoded.extend_from_slice(&samples);
                }
            }
            let voice = energy(&decoded, 0, 500.);
            assert!(voice > 1_000_000.);
            if selected {
                assert!(energy(&decoded, 0, 1000.) > voice * 0.3);
                assert!(energy(&decoded, 1, 2000.) > voice * 0.3);
                assert!(energy(&decoded, 0, 1000.) > 3. * energy(&decoded, 1, 1000.));
            } else {
                assert!(energy(&decoded, 0, 1000.) < voice * 0.1);
            }
        }
        drop((watcher, game, mic));
        host.stop().await?;
        Ok(())
    })
    .await
}
