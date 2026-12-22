use super::*;

#[test]
fn rtp_time_extends_across_wraparound_and_never_goes_back() {
    let mut audio = Order::new(Kind::Audio);
    let near_wrap = u32::MAX - 959;
    let Admit::Send(first) = audio.admit(false, 0, near_wrap) else {
        panic!()
    };
    let Admit::Send(second) = audio.admit(false, 0, near_wrap.wrapping_add(960)) else {
        panic!()
    };
    let Admit::Send(third) = audio.admit(false, 0, near_wrap.wrapping_add(1920)) else {
        panic!()
    };
    assert_eq!((second - first, third - second), (960, 960));
    // A late packet or a repeated time is dropped, never written backwards.
    assert_eq!(
        audio.admit(false, 0, near_wrap.wrapping_add(960)),
        Admit::Drop(false)
    );
    assert_eq!(
        audio.admit(false, 0, near_wrap.wrapping_add(1920)),
        Admit::Drop(false)
    );
    let Admit::Send(fourth) = audio.admit(false, 0, near_wrap.wrapping_add(2880)) else {
        panic!()
    };
    assert_eq!(fourth - third, 960);
}

#[test]
fn video_waits_for_key_frames_and_drops_reordered_frames() {
    let mut video = Order::new(Kind::Video);
    // A fresh viewer skips deltas until a key frame.
    assert_eq!(video.admit(false, 10, 1000), Admit::Drop(true));
    assert!(matches!(video.admit(true, 11, 4000), Admit::Send(_)));
    assert!(matches!(video.admit(false, 12, 7000), Admit::Send(_)));
    // Frame 14 overtook frame 13: 14 is sent only after a key frame, and
    // the late 13 is never written behind it.
    assert_eq!(video.admit(false, 14, 13000), Admit::Drop(true));
    assert_eq!(video.admit(false, 13, 10000), Admit::Drop(false));
    assert_eq!(video.admit(false, 15, 16000), Admit::Drop(true));
    assert!(matches!(video.admit(true, 16, 19000), Admit::Send(_)));
    // Sequence wraps modulo 256.
    let mut video = Order::new(Kind::Video);
    assert!(matches!(video.admit(true, 255, 0), Admit::Send(_)));
    assert!(matches!(video.admit(false, 0, 3000), Admit::Send(_)));
    // A frame whose time does not advance breaks the chain.
    assert_eq!(video.admit(false, 1, 3000), Admit::Drop(true));
    assert_eq!(video.admit(false, 2, 6000), Admit::Drop(true));
}

fn frame(sequence: u8) -> media::Media {
    media::Media {
        track: 3,
        kind: Kind::Video,
        codec: Codec::Vp8,
        keyframe: false,
        sequence,
        rtp_time: u32::from(sequence) * 3000,
        payload: Bytes::from_static(&[1]),
    }
}

#[test]
fn only_admitted_and_written_video_counts_as_browser_egress() {
    let meter = crate::health::EgressMeter::default();
    let mut viewer = Order::new(Kind::Video);
    let mut written = 0;
    let mut send = |viewer: &mut Order, unit: &media::Media, accepted: bool| {
        deliver(viewer, unit, Some(&meter), |_| {
            written += 1;
            accepted
        })
    };
    let mut key = frame(10);
    key.keyframe = true;
    key.payload = Bytes::from_static(&[0; 1000]);
    let mut delta = frame(11);
    delta.payload = Bytes::from_static(&[0; 300]);
    // A delta before any key frame: dropped by the gateway, not written.
    assert_eq!(send(&mut viewer, &frame(9), true), Admit::Drop(true));
    // Key frame admitted but the RTP writer refuses it: not egress.
    assert_eq!(send(&mut viewer, &key, false), Admit::Drop(true));
    assert_eq!(viewer.last, None);
    assert_eq!(send(&mut viewer, &delta, true), Admit::Drop(true));
    // Only a successfully written recovery keyframe restarts prediction.
    key.sequence = 12;
    key.rtp_time = 36_000;
    assert!(matches!(send(&mut viewer, &key, true), Admit::Send(_)));
    delta.sequence = 13;
    delta.rtp_time = 39_000;
    // Delta admitted and written: counted.
    assert!(matches!(send(&mut viewer, &delta, true), Admit::Send(_)));
    // A duplicate (reordered) delta is dropped, never written.
    assert_eq!(send(&mut viewer, &delta, true), Admit::Drop(false));
    // A gap: the next delta is dropped until a key frame.
    let mut late = frame(15);
    late.payload = Bytes::from_static(&[0; 500]);
    assert_eq!(send(&mut viewer, &late, true), Admit::Drop(true));
    assert_eq!(written, 3);
    assert_eq!(meter.total(), 1300);
    key.sequence = 16;
    key.rtp_time = 48_000;
    assert!(matches!(deliver(&mut viewer, &key, None, |_| true), Admit::Send(_)));
    assert_eq!(deliver(&mut viewer, &frame(17), None, |_| false), Admit::Drop(true));
    assert_eq!(deliver(&mut viewer, &frame(18), None, |_| true), Admit::Drop(true));
    // Audio is never video egress.
    let mut audio = Order::new(Kind::Audio);
    let mut voice = frame(1);
    voice.kind = Kind::Audio;
    assert!(matches!(deliver(&mut audio, &voice, Some(&meter), |_| true), Admit::Send(_)));
    assert_eq!(meter.total(), 1300);
}

fn sequences(units: Vec<media::Media>) -> Vec<u8> {
    units.into_iter().map(|u| u.sequence).collect()
}

#[test]
fn a_late_first_keyframe_and_a_fresh_keyframe_after_sequence_wrap_can_start_playback() {
    let now = Instant::now();
    let mut reorder = Reorder::default();
    let mut viewer = Order::new(Kind::Video);
    let mut key = frame(30);
    key.keyframe = true;
    assert!(reorder.push(frame(31), now).is_empty());
    let ready = reorder.push(key.clone(), now);
    assert_eq!(
        ready.iter().map(|u| u.sequence).collect::<Vec<_>>(),
        [30, 31]
    );
    for u in ready {
        assert!(matches!(
            viewer.admit(u.keyframe, u.sequence, u.rtp_time),
            Admit::Send(_)
        ));
    }
    let mut recovery = frame(200);
    recovery.keyframe = true;
    assert_eq!(sequences(reorder.push(recovery.clone(), now)), [200]);
    assert!(matches!(
        viewer.admit(true, recovery.sequence, recovery.rtp_time),
        Admit::Send(_)
    ));
    assert!(reorder.push(key.clone(), now).is_empty());
    assert_eq!(
        viewer.admit(true, key.sequence, key.rtp_time),
        Admit::Drop(false)
    );
}

#[test]
fn reorder_restores_frame_order_and_bounds_waiting() {
    let start = Instant::now();
    let mut order = Reorder::default();
    let mut first = frame(254);
    first.keyframe = true;
    assert_eq!(sequences(order.push(first, start)), [254]);
    // 0 overtakes 255 (a large key frame): held, then both in order.
    assert!(order.push(frame(0), start).is_empty());
    assert_eq!(order.deadline(), Some(start + REORDER_WAIT));
    assert_eq!(sequences(order.push(frame(255), start)), [255, 0]);
    // Duplicates and late frames are dropped.
    assert!(order.push(frame(255), start).is_empty());
    // A lost frame stops holding back later ones after REORDER_WAIT.
    assert!(order.push(frame(2), start).is_empty());
    assert!(order.push(frame(3), start).is_empty());
    assert!(order.expire(start + REORDER_WAIT / 2).is_empty());
    assert_eq!(sequences(order.expire(start + REORDER_WAIT)), [2, 3]);
    assert!(order.push(frame(1), start).is_empty());
    // Even tiny frames cannot exceed the send window.
    let end = 6 + VIDEO_IN_FLIGHT as u8;
    for sequence in 6..end {
        assert!(order.push(frame(sequence), start).is_empty());
    }
    assert_eq!(
        sequences(order.push(frame(end), start)),
        (6..=end).collect::<Vec<_>>()
    );
}

#[test]
fn ingress_loss_delivers_a_restart_immediately_but_marks_dependent_frames() {
    let now = Instant::now();
    let mut next = 255;
    let mut watch = Reorder::default();
    let mut decoder = Order::new(Kind::Video);
    for (i, (contiguous, keyframe, expected)) in [
        (true, true, 255),
        (false, true, 0),
        (true, false, 1),
        (false, false, 3),
        (true, true, 4),
    ].into_iter().enumerate() {
        let seq = publication_sequence(&mut next, contiguous, keyframe);
        assert_eq!(seq, expected);
        let mut unit = frame(seq);
        unit.rtp_time = i as u32 * 1500;
        unit.keyframe = keyframe;
        let at = now + Duration::from_millis(i as u64 * 60);
        let ready = watch.push(unit, at);
        let admit = decoder.admit(keyframe, seq, i as u32 * 1500);
        if !contiguous && !keyframe {
            assert!(ready.is_empty());
            assert_eq!(sequences(watch.expire(at + REORDER_WAIT)), [seq]);
            assert_eq!(admit, Admit::Drop(true));
        } else {
            assert_eq!(sequences(ready), [seq]);
            assert!(matches!(admit, Admit::Send(_)));
        }
    }
}

#[test]
fn paced_delta_overtaken_by_small_frames_keeps_its_deadline_and_byte_bound() {
    let now = Instant::now();
    let mut order = Reorder::default();
    let mut key = frame(0);
    key.keyframe = true;
    assert_eq!(sequences(order.push(key, now)), [0]);
    for n in 2..=18 {
        assert!(order.push(frame(n), now).is_empty());
    }
    assert_eq!(order.deadline(), Some(now + REORDER_WAIT));
    let mut large = frame(1);
    large.payload = Bytes::from(vec![0; 356_261]);
    assert_eq!(
        sequences(order.push(large, now + Duration::from_millis(2))),
        (1..=18).collect::<Vec<_>>()
    );
    // A real gap still expires, even when more than eight frames follow.
    for n in 20..=30 {
        assert!(order.push(frame(n), now).is_empty());
    }
    assert_eq!(sequences(order.expire(now + REORDER_WAIT)), (20..=30).collect::<Vec<_>>());
    // Sparse arrivals can require more than one skip to restore the
    // original bound when a large unit arrives behind small ones.
    for n in (32..=52).step_by(2) {
        assert!(order.push(frame(n), now).is_empty());
    }
    let mut big = frame(54);
    big.payload = Bytes::from(vec![0; frame::MAX_FRAME - 1]);
    assert_eq!(sequences(order.push(big, now)), [32, 34, 36, 38]);
    assert_eq!(order.held.len(), REORDER_HELD);
}

fn video_outgoing(mid: Mid) -> Outgoing {
    Outgoing {
        mid,
        pt: Pt::from(96),
        order: Order::new(Kind::Video),
        codec: Codec::Vp8,
        last_request: None,
        watch_kf_in_flight: false,
        av1_seq_hdr: None,
        tx_ssrc: None,
        tx_rtx_ssrc: None,
        inflight: VecDeque::new(),
        last_keyframe_sent_at: None,
        burst_repaired_at: None,
        last_keyframe_drained_at: None,
        last_keyframe_bytes: 0,
        shedding: false,
        last_shed_keyframe: None,
        sample: Default::default(),
        diag: TxDiagCounters::default(),
    }
}

#[test]
fn burst_loss_requests_one_reference_only_on_an_uncongested_single_watch() {
    let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    let mut session = Session::new(0, 2, permit, None, &[], "", None, None);
    let (control, mut requests) = mpsc::channel(10);
    session.watch_control = Some(control);
    session.bwe_enabled = true;
    session.watched_video_tracks.push(21);
    let mid = Mid::from("a");
    session.outgoing.insert(21, video_outgoing(mid));
    let start = session.created;
    let stats = |ms, loss| Event::PeerStats(str0m::stats::PeerStats {
        peer_bytes_rx: 0,
        peer_bytes_tx: 0,
        bytes_rx: 0,
        bytes_tx: 0,
        timestamp: start + Duration::from_millis(ms),
        bwe_tx: Some(Bitrate::kbps(12_000)),
        egress_loss_fraction: loss,
        ingress_loss_fraction: None,
        rtt: None,
        selected_candidate_pair: None,
    });
    let received = |session: &mut Session, ms| session.received_input(start + Duration::from_millis(ms));
    received(&mut session, 900);
    session.event(stats(900, Some(0.20)));
    session.event(stats(2_000, None));
    session.event(stats(2_100, Some(0.049)));
    session.watched_video_tracks.push(22);
    session.event(stats(2_200, Some(0.25)));
    session.watched_video_tracks.pop();
    assert!(requests.try_recv().is_err());
    received(&mut session, 2_280);
    session.event(stats(2_300, Some(0.05)));
    assert_eq!(requests.try_recv(), Ok(21));
    for ms in (2_400..=5_000).step_by(100) {
        session.event(stats(ms, Some(0.10)));
    }
    session.event(stats(6_900, Some(0.10)));
    assert!(requests.try_recv().is_err(), "persistent loss caused a request loop");
    session.outgoing.get_mut(&21).unwrap().shedding = true;
    received(&mut session, 8_970);
    session.event(stats(9_000, Some(0.10)));
    session.outgoing.get_mut(&21).unwrap().shedding = false;
    session.event(stats(9_500, Some(0.10)));
    assert!(requests.try_recv().is_err(), "must not bypass shed recovery");
    received(&mut session, 11_000);
    session.event(stats(11_600, Some(0.10)));
    assert!(requests.try_recv().is_err(), "loss alone must not trigger repair");
    received(&mut session, 13_700);
    session.event(stats(13_800, Some(0.10)));
    assert_eq!(requests.try_recv(), Ok(21));

    // A test relay observed short interruptions with split return gaps.
    // Wait out the previous loss episode, then replay each observed shape.
    for (index, (gap, rtt, repair)) in [
        (78, Some(56), false), // sustained downlink queue
        (78, None, false),
        (59, Some(10), false),
        (63, Some(12), true),  // outage with a feedback packet in the middle
        (78, Some(14), true),
        (85, None, true),      // preserve the original no-RTT fallback
    ].into_iter().enumerate() {
        let t = 17_000 + index as u64 * 3_000;
        for offset in (0..=400).step_by(40) {
            received(&mut session, t + offset);
        }
        received(&mut session, t + 400 + gap);
        let mut event = stats(t + 500, Some(0.13));
        if let Event::PeerStats(sample) = &mut event {
            sample.rtt = rtt.map(Duration::from_millis);
        }
        session.event(event);
        assert_eq!(requests.try_recv().ok(), repair.then_some(21), "gap {gap}, RTT {rtt:?}");
    }
    // Same short return gap with 40 ms of propagation delay. Allow
    // repair at +8 ms, but neither a +25 ms queue nor a stale baseline.
    for (t, rtt, repair) in [(36_000, 48, true), (39_000, 65, false), (51_000, 48, false)] {
        if t < 50_000 {
            let mut good = stats(t, Some(0.0));
            if let Event::PeerStats(sample) = &mut good {
                sample.rtt = Some(Duration::from_millis(40));
            }
            session.event(good);
        }
        for offset in (0..=400).step_by(40) {
            received(&mut session, t + offset);
        }
        received(&mut session, t + 478);
        let mut event = stats(t + 500, Some(0.13));
        if let Event::PeerStats(sample) = &mut event {
            sample.rtt = Some(Duration::from_millis(rtt));
        }
        session.event(event);
        assert_eq!(requests.try_recv().ok(), repair.then_some(21), "time {t}");
    }
}

#[test]
fn browser_plis_coalesce_per_track() {
    let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    let mut session = Session::new(0, 2, permit, None, &[], "", None, None);
    let (control, mut requests) = mpsc::channel(4);
    session.watch_control = Some(control);
    for (mid, track) in [(Mid::from("a"), 1), (Mid::from("b"), 2)] {
        session.routes.insert(mid, Route::Watch { track });
        session.outgoing.insert(track, video_outgoing(mid));
        let request = str0m::media::KeyframeRequest {
            mid,
            rid: None,
            kind: KeyframeRequestKind::Pli,
        };
        session.event(Event::KeyframeRequest(request));
        session.event(Event::KeyframeRequest(request));
        assert_eq!(requests.try_recv(), Ok(track));
        assert_eq!(requests.try_recv(), Err(mpsc::error::TryRecvError::Empty));
    }
}

#[test]
fn rate_cap_follows_the_host_allocation() {
    let start = Instant::now();
    let (a, b) = (Mid::from("a"), Mid::from("b"));
    let mut cap = RateCap {
        mids: vec![a, b],
        has_host_target: true,
        request: 2_000,
        startup: 2_000,
        audio: 128,
        ..Default::default()
    };
    // Limit startup even before both long polls have delivered their grants.
    assert_eq!(cap.decide(start), Some(4_128));
    cap.host_budget = Some(2_500);
    cap.targets.insert(a, 2_000);
    assert_eq!(cap.decide(start), Some(2_628));
    cap.host_budget = None;
    cap.targets.insert(b, 2_000);
    assert_eq!(cap.decide(start), Some(4_128));
    // A budget split: the aggregate of both tracks plus audio.
    cap.targets.insert(b, 600);
    assert_eq!(cap.decide(start), Some(2_728));
    cap.sent = Some((2_728, start));
    assert_eq!(cap.decide(start + REMB_REFRESH / 2), None);
    assert_eq!(cap.decide(start + REMB_REFRESH), Some(2_728));
    // An unwatched track keeps its startup rate.
    cap.targets.insert(a, 0);
    assert_eq!(cap.decide(start + REMB_REFRESH), Some(2_728));
    // Update and periodically refresh the restored grant.
    cap.targets.insert(a, 2_000);
    cap.targets.insert(b, 2_000);
    assert_eq!(cap.decide(start), Some(4_128));
    cap.sent = Some((4_128, start));
    assert_eq!(cap.decide(start + REMB_REFRESH * 5), Some(4_128));
    // Downstream viewer BWE caps below the host grant and lifts on recovery.
    cap.viewer_bwe.insert(a, 900);
    assert_eq!(cap.decide(start), Some(3_028));
    cap.sent = Some((3_028, start));
    // Small upward jitter (<5%) waits for refresh; decreases fire immediately.
    cap.viewer_bwe.insert(a, 920);
    assert_eq!(cap.decide(start + REMB_REFRESH / 4), None);
    cap.viewer_bwe.insert(a, 850);
    assert_eq!(cap.decide(start + REMB_REFRESH / 4), Some(2_978));
    cap.viewer_bwe.remove(&a);
    assert_eq!(cap.decide(start + REMB_REFRESH / 4), Some(4_128));
}

#[test]
fn rate_cap_engages_for_congested_viewer_without_host_budget_and_releases() {
    let start = Instant::now();
    let a = Mid::from("a");
    let mut cap = RateCap {
        mids: vec![a],
        has_host_target: false,
        startup: DEFAULT_VIDEO_START_KBPS,
        audio: 128,
        ..Default::default()
    };
    // Clean link (no viewer BWE or BWE >= startup): sends no REMB.
    assert_eq!(cap.decide(start), None);
    cap.viewer_bwe.insert(a, 9_000);
    assert_eq!(cap.decide(start), None);
    // Congested viewer drops below startup: REMB engages immediately.
    cap.viewer_bwe.insert(a, 1_100);
    cap.viewer_bwe_engaged = true;
    assert_eq!(cap.decide(start), Some(1_228));
    cap.sent = Some((1_228, start));
    // Viewer disconnects or recovers: emits one release REMB.
    cap.viewer_bwe.remove(&a);
    assert_eq!(cap.decide(start + REMB_REFRESH / 4), Some(RELEASE_REMB_KBPS));
    cap.sent = Some((RELEASE_REMB_KBPS, start));
    cap.viewer_bwe_engaged = false;
    assert_eq!(cap.decide(start + REMB_REFRESH * 2), None);
}

#[test]
fn native_pressure_is_scoped_to_the_reporting_viewer_and_current_grant() {
    let now = Instant::now();
    let later = now + Duration::from_millis(150);
    let mut b = TrackBwe::default();
    let key = (2, 21);
    b.update_viewer_at(2, &[21], 1, 24_000, now);
    b.update_viewer_at(2, &[21], 2, 26_000, now);
    b.note_relayed_grant(key, 12_000, now);
    assert!(!b.note_native_pressure(key, 1, 12_000, now), "grant without a hint consumer");
    assert_eq!(b.native_hint(key, now), Some(24_000));
    assert!(!b.note_native_pressure(key, 1, 12_000, now + Duration::from_millis(300)), "stale consumer");
    b.note_native_pressure(key, 1, 6_000, now);
    assert_eq!(b.native_hint(key, now), Some(24_000), "already constrained");
    b.note_native_pressure(key, 1, 12_000, now);
    assert_eq!(b.native_hint(key, later), Some(5_400));
    assert_eq!(b.fresh_for(key, later), Some(24_000), "BWE stays measured");
    assert_eq!(b.native_hint(key, now + Duration::from_millis(600)), Some(24_000));
    b.update_viewer_at(2, &[21], 3, 25_000, now);
    assert_eq!(b.native_hint(key, now), Some(24_000), "larger audience");
    b.remove_viewer_at(2, &[21], 3, now);
    b.update_viewer_at(2, &[21], 1, 800, now);
    assert_eq!(b.native_hint(key, later), Some(26_000), "extreme outlier");
    b.update_viewer_at(2, &[21], 1, 4_000, now);
    assert_eq!(b.native_hint(key, later), Some(4_000), "real lower estimate wins");
    b.note_relayed_grant(key, 18_000, later);
    b.update_viewer_at(2, &[21], 1, 24_000, later);
    assert_eq!(b.native_hint(key, later), Some(24_000));
    b.note_native_pressure(key, 1, 18_000, later);
    b.remove_viewer_at(2, &[21], 1, later);
    assert_eq!(b.native_hint(key, later), Some(26_000));
    b.update_viewer_at(2, &[21], 1, 23_000, later);
    assert_eq!(b.native_hint(key, later), Some(23_000));
}

#[test]
fn legacy_and_manual_reads_refresh_probe_headroom_without_arming_or_inheriting_pressure() {
    let now = Instant::now();
    let mut b = TrackBwe::default();
    let key = (2, 21);
    for tick in 0..=48 {
        let at = now + Duration::from_millis(tick * 125);
        let grant = if tick < 40 { 6_000 } else { 20_000 };
        b.update_viewer_at(2, &[21], 1, 24_000, at);
        assert_eq!(b.relay_hint(key, grant, false, at), Some(24_000));
        assert_eq!(b.probe_target_at(2, &[21], at), Some(grant * 3 / 2));
        assert!(!b.note_native_pressure(key, 1, grant, at));
    }

    let at = now + Duration::from_secs(6);
    assert_eq!(b.relay_hint(key, 20_000, true, at), Some(24_000));
    assert!(b.note_native_pressure(key, 1, 20_000, at));
    assert_eq!(b.relay_hint(key, 20_000, true, at), Some(9_000));
    assert_eq!(b.relay_hint(key, 20_000, false, at), Some(24_000));
    assert!(!b.note_native_pressure(key, 1, 20_000, at));
    assert_eq!(b.relay_hint(key, 20_000, true, at), Some(24_000));
}

#[test]
fn native_pressure_needs_queued_loss_and_live_feedback() {
    let run = |loss: f32, delay_ms: u64, blackout: bool, stale: bool| {
        let start = Instant::now();
        let now = start + Duration::from_secs(3);
        let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
        let mut s = Session::new(1, 2, permit, None, &[], "", None, None);
        s.created = start;
        s.bwe_enabled = true;
        s.watched_video_tracks.push(21);
        s.outgoing.insert(21, video_outgoing(Mid::from("a")));
        let shared: Arc<Mutex<TrackBwe>> = Arc::default();
        s.track_bwe = Some(shared.clone());
        let key = (2, 21);
        let estimate = Bitrate::kbps(24_000);
        s.event(Event::EgressBitrateEstimate(BweKind::Twcc { estimate, can_probe: true }));
        shared.lock().unwrap().note_relayed_grant(key, 12_000, now);
        shared.lock().unwrap().update_viewer_at(2, &[21], 1, 24_000, now);
        shared.lock().unwrap().native_hint(key, now);
        let stats = |timestamp, loss, ms| Event::PeerStats(str0m::stats::PeerStats {
            peer_bytes_rx: 0, peer_bytes_tx: 0, bytes_rx: 0, bytes_tx: 0,
            timestamp, bwe_tx: Some(estimate), egress_loss_fraction: Some(loss),
            ingress_loss_fraction: None, rtt: Some(Duration::from_millis(ms)),
            selected_candidate_pair: None,
        });
        s.incoming_rate_kbps = Some(12_000);
        s.incoming_rate_window_start = now - Duration::from_millis(300);
        s.last_input = now - Duration::from_millis(100);
        s.event(stats(s.last_input, 0.0, 40));
        if !stale {
            if !blackout {
                s.received_input(now - Duration::from_millis(50));
            }
            s.received_input(now);
        }
        s.event(stats(now, loss, 40 + delay_ms));
        let hint = shared.lock().unwrap().native_hint(key, now);
        // Rolling losses do not keep the initial ceiling alive.
        for n in 1..=7 {
            let at = now + Duration::from_millis(100 * n);
            s.last_input = at;
            s.incoming_rate_window_start = at;
            s.event(stats(at, loss, 40 + delay_ms));
        }
        assert_eq!(shared.lock().unwrap().native_hint(key, now + Duration::from_millis(700)), Some(24_000));
        hint
    };
    assert_eq!(run(0.15, 55, false, false), Some(5_400));
    assert_eq!(run(0.15, 10, false, false), Some(24_000));
    assert_eq!(run(0.01, 55, false, false), Some(24_000));
    assert_eq!(run(0.15, 55, true, false), Some(24_000));
    assert_eq!(run(0.15, 55, false, true), Some(24_000));
}

#[test]
fn six_watch_legs_adapt_pairs_after_hold_guard_extremes_and_expire() {
    let mut bwe = TrackBwe::default();
    let t0 = Instant::now();
    for (viewer, tracks) in [(1, [2, 3]), (2, [1, 3]), (3, [1, 2])] {
        bwe.update_viewer_at(7, &tracks, viewer, 80_000, t0);
    }
    // Each track has exactly two viewers. A sudden drop on viewer 1 is held
    // during `PAIR_TRANSIENT_HOLD` so a brief dip does not drag down its peer.
    bwe.update_viewer_at(7, &[2, 3], 1, 12_000, t0);
    for track in 1..=3 {
        assert_eq!(bwe.fresh_for((7, track), t0), Some(40_000));
    }
    // Once sustained past the transient hold, the two-viewer tracks (2 and 3)
    // adapt down to viewer 1's 6 Mbps estimate while unaffected track 1 stays high.
    let sustained = t0 + PAIR_TRANSIENT_HOLD;
    assert_eq!(bwe.fresh_for((7, 1), sustained), Some(40_000));
    assert_eq!(bwe.fresh_for((7, 2), sustained), Some(6_000));
    assert_eq!(bwe.fresh_for((7, 3), sustained), Some(6_000));
    // An extreme collapsed estimate (< PAIR_ADAPT_MIN_KBPS per track) stays
    // isolated so it cannot drag the healthy peer to an unwatchable rate.
    bwe.update_viewer_at(7, &[2, 3], 1, 2_000, sustained);
    let after_extreme = sustained + PAIR_TRANSIENT_HOLD;
    assert_eq!(bwe.fresh_for((7, 2), after_extreme), Some(40_000));
    assert_eq!(bwe.fresh_for((7, 3), after_extreme), Some(40_000));
    // Returning to 6 Mbps per track and having viewer 2 drop to 7 Mbps per track
    // makes both viewers on track 3 agree immediately (6_000 * 2 >= 7_000).
    bwe.update_viewer_at(7, &[2, 3], 1, 12_000, after_extreme);
    bwe.update_viewer_at(7, &[1, 3], 2, 14_000, after_extreme);
    assert_eq!(bwe.fresh_for((7, 3), after_extreme), Some(6_000));
    assert_eq!(bwe.fresh_for((7, 2), after_extreme), Some(40_000));
    assert_eq!(bwe.fresh_for((8, 3), after_extreme), None);
    assert_eq!(
        bwe.fresh_for((7, 3), after_extreme + Duration::from_secs(5)),
        None
    );
    bwe.remove_viewer_at(7, &[2, 3], 1, after_extreme);
    assert_eq!(bwe.fresh_for((7, 3), after_extreme), Some(7_000));
    bwe.update_viewer_at(7, &[1, 3], 2, 80_000, after_extreme);
    assert_eq!(bwe.fresh_for((7, 3), after_extreme), Some(40_000));
}

#[test]
fn trace_is_bounded_and_reads_are_independent() {
    let metrics = crate::health::StreamMetrics::default();
    for leg in 0..300 {
        metrics.sample(crate::health::WatchSample { leg, ..Default::default() });
    }
    let trace = metrics.recent(0);
    assert_eq!(trace.len(), 256);
    assert_eq!(trace[0].leg, 44);
    assert_eq!(trace, metrics.recent(0));
}

#[test]
fn browser_viewer_probe_tracks_grant_changes_without_inventing_delivery_feedback() {
    let mut bwe = TrackBwe::default();
    bwe.register_publisher(1, 21, 10, Some(2_000));
    assert_eq!(bwe.probe_target(1, &[21]), Some(3_000));
    bwe.update_grant((1, 21), 10, 20_000);
    assert_eq!(bwe.probe_target(1, &[21]), Some(30_000));
    assert_eq!(bwe.effective_for((1, 21)), None);
    bwe.update_grant((1, 21), 10, 2_000);
    bwe.update_grant((1, 21), 9, 50_000);
    assert_eq!(bwe.probe_target(1, &[21]), Some(3_000));
    assert_eq!(bwe.probe_target(1, &[21, 22]), None);
}

#[test]
fn native_probe_recovery_waits_for_a_clear_path_and_spaces_retries() {
    let now = Instant::now();
    let mut recovery = ProbeRecovery::default();
    let mut desired = |secs, estimate, busy| {
        recovery.target(now + Duration::from_secs(secs), 18_000, estimate, busy)
    };
    assert_eq!(desired(0, None, false), 18_000);
    assert_eq!(desired(1, Some(12_000), false), 18_000);
    assert_eq!(desired(2, Some(5_000), false), 12_000);
    assert_eq!(desired(8, Some(5_000), true), 12_000);
    assert_eq!(desired(9, Some(5_000), false), 12_000);
    assert_eq!(desired(13, Some(5_000), false), 12_000);
    assert_eq!(desired(14, Some(5_000), false), 18_000);
    assert_eq!(desired(15, Some(5_000), false), 12_000);
    assert_eq!(desired(20, Some(5_000), false), 18_000);
    assert_eq!(desired(21, Some(15_000), false), 18_000);
    assert_eq!(desired(30, Some(5_000), false), 12_000);
}

#[test]
fn probe_recovery_hysteresis_closes_grant_dead_zone_and_follows_up_clean_jumps() {
    let start = Instant::now();
    let at = |secs| start + Duration::from_secs(secs);

    // 1. Shared-budget neonPaceShared shape: grant 7_500 -> desired 11_250,
    // enter < 5_625, exit >= 9_375 (125% of grant). A clean link already at
    // 7_934 never enters recovery; a previously constrained link climbing from
    // 4_641 -> 7_934 (+71%) stays in recovery, re-arms without padding, and
    // fires ONE follow-up probe 2 s after Probe #1 instead of stranding in
    // [5_625, 9_375).
    let mut clean = ProbeRecovery::default();
    assert_eq!(clean.target(at(0), 11_250, Some(7_934), false), 11_250);
    assert_eq!(clean.minimum_kbps, 0);

    let mut shared = ProbeRecovery::default();
    assert_eq!(shared.target(at(0), 11_250, Some(4_641), false), 7_500);
    assert_eq!(shared.minimum_kbps, 0);
    // 6 s periodic probe fires with 85% padding while deeply constrained.
    assert_eq!(shared.target(at(6), 11_250, Some(4_641), false), 11_250);
    assert_eq!(shared.minimum_kbps, 4_641 / 20 * 17);
    // Probe #1 jumps to 7_934 (>= +40% and still < 9_375): re-arms desired
    // without padding and schedules one follow-up on the next refresh.
    assert_eq!(shared.target(at(7), 11_250, Some(7_934), false), 7_500);
    assert_eq!(shared.minimum_kbps, 0);
    assert_eq!(shared.target(at(8), 11_250, Some(7_934), false), 11_250);
    assert_eq!(shared.minimum_kbps, 0);
    // If still below 9_375 after the single follow-up, do NOT chain every 2 s;
    // return to the 6 s spacing.
    assert_eq!(shared.target(at(9), 11_250, Some(7_934), false), 7_500);
    assert_eq!(shared.target(at(10), 11_250, Some(7_934), false), 7_500);
    assert_eq!(shared.target(at(13), 11_250, Some(7_934), false), 7_500);
    assert_eq!(shared.target(at(14), 11_250, Some(7_934), false), 11_250);
    // Crossing 125% of grant (9_375) exits recovery cleanly.
    assert_eq!(shared.target(at(15), 11_250, Some(9_375), false), 11_250);
    assert_eq!(shared.minimum_kbps, 0);
    assert_eq!(shared.target(at(16), 11_250, Some(7_934), false), 11_250);

    // 2. Single-cap neonPaceRTX shape: grant 12_000 -> desired 18_000,
    // 4_897 -> 8_787 (+79%) follows up at +2 s; a smaller cap fluctuation
    // (< +40%) or busy path does NOT trigger a follow-up.
    let mut rtx = ProbeRecovery::default();
    assert_eq!(rtx.target(at(0), 18_000, Some(4_897), false), 12_000);
    assert_eq!(rtx.target(at(6), 18_000, Some(4_897), false), 18_000);
    assert_eq!(rtx.minimum_kbps, 4_897 / 20 * 17);
    assert_eq!(rtx.target(at(7), 18_000, Some(8_787), false), 12_000);
    assert_eq!(rtx.minimum_kbps, 0);
    assert_eq!(rtx.target(at(8), 18_000, Some(8_787), false), 18_000);
    assert_eq!(rtx.minimum_kbps, 8_787 / 20 * 17);

    let mut capped = ProbeRecovery::default();
    assert_eq!(capped.target(at(0), 18_000, Some(4_897), false), 12_000);
    assert_eq!(capped.target(at(6), 18_000, Some(4_897), false), 18_000);
    // +33% (< +40%) stays on the 6 s interval.
    assert_eq!(capped.target(at(7), 18_000, Some(6_500), false), 12_000);
    assert_eq!(capped.target(at(8), 18_000, Some(6_500), false), 12_000);
    assert_eq!(capped.target(at(12), 18_000, Some(6_500), false), 18_000);
    // Becoming busy cancels an armed follow-up.
    assert_eq!(capped.target(at(13), 18_000, Some(9_500), false), 12_000);
    assert_eq!(capped.target(at(14), 18_000, Some(9_500), true), 12_000);
    assert_eq!(capped.target(at(15), 18_000, Some(9_500), false), 12_000);
}

#[test]
fn recovery_padding_lasts_one_refresh_and_requires_clear_recent_feedback() {
    let start = Instant::now();
    let mut recovery = ProbeRecovery::default();
    for (sec, estimate, busy, expected) in [
        (0, Some(5_000), false, 0),
        (6, Some(5_000), true, 0),
        (11, Some(5_000), false, 0),
        (12, Some(5_000), false, 4_250),
        (13, Some(5_000), false, 0),
        (18, Some(5_000), false, 4_250),
        (19, None, false, 0),
        (25, Some(5_000), false, 0),
        (31, Some(10_000), false, 0),
    ] {
        recovery.target(start + Duration::from_secs(sec), 18_000, estimate, busy);
        assert_eq!(recovery.minimum_kbps, expected, "at {sec}s");
    }
}

#[test]
fn native_sender_grants_set_probe_headroom_only_while_fresh() {
    let mut bwe = TrackBwe::default();
    let start = Instant::now();
    // Unknown native tracks keep the delivered-rate ratchet (no target).
    assert_eq!(bwe.probe_target_at(1, &[21, 22], start), None);
    bwe.note_relayed_grant((1, 21), 7_500, start);
    bwe.note_relayed_grant((1, 22), 7_500, start);
    assert_eq!(bwe.probe_target_at(1, &[21, 22], start), Some(22_500));
    // A raised grant lifts the probe at once, not one estimate cycle at a time.
    bwe.note_relayed_grant((1, 21), 22_500, start + Duration::from_millis(500));
    assert_eq!(bwe.probe_target_at(1, &[21, 22], start + Duration::from_millis(500)), Some(45_000));
    // Probe headroom is never delivery evidence: no viewer cap appears.
    assert_eq!(bwe.effective_for((1, 21)), None);
    // A registered browser publisher's grant wins over a relayed one.
    bwe.register_publisher(1, 22, 9, Some(2_000));
    assert_eq!(bwe.probe_target_at(1, &[22], start + Duration::from_millis(500)), Some(3_000));
    // A sender that stops asking (left, Manual) no longer drives probing.
    let late = start + Duration::from_secs(5);
    assert_eq!(bwe.probe_target_at(1, &[21], late), None);
    bwe.note_relayed_grant((1, 23), 4_000, late);
    assert!(!bwe.relayed.contains_key(&(1, 21)));
    bwe.note_relayed_grant((1, 23), 0, late);
    assert!(bwe.relayed.is_empty());
}

#[test]
fn track_bwe_ignores_outlier_viewers_adapts_for_majority_and_recovers() {
    let mut bwe = TrackBwe::default();
    bwe.register_publisher(2, 101, 10, Some(10_000));
    assert_eq!(bwe.requested_for((2, 101)), Some(10_000));
    assert_eq!(bwe.effective_for((2, 101)), None);

    // Single viewer: adapts directly.
    assert_eq!(bwe.update_viewer(2, &[101], 20, 4_000), vec![10]);
    assert_eq!(bwe.effective_for((2, 101)), Some(4_000));

    // Second viewer on an extreme outlier link (1200 < 20% of 10_000 request
    // and < 50% of 4000) is ignored even once sustained; healthy viewer keeps 4000.
    assert_eq!(bwe.update_viewer(2, &[101], 21, 1_200), Vec::<u64>::new());
    assert_eq!(bwe.effective_for((2, 101)), Some(4_000));
    assert_eq!(
        bwe.fresh_for((2, 101), Instant::now() + PAIR_TRANSIENT_HOLD * 2),
        Some(4_000)
    );

    // Third viewer also slow (1400): now majority (2/3) are slow, so publisher adapts down.
    assert_eq!(bwe.update_viewer(2, &[101], 22, 1_400), vec![10]);
    assert_eq!(bwe.effective_for((2, 101)), Some(1_200));

    // Viewer 22 recovers to 6000 -> viewer 21 (1200) is an outlier again (< 50% of 4000)
    // and effective jumps straight back to 4000!
    assert_eq!(bwe.update_viewer(2, &[101], 22, 6_000), vec![10]);
    assert_eq!(bwe.effective_for((2, 101)), Some(4_000));

    // Non-outlier slower viewer (2500 >= 50% of 4000) DOES adapt the track.
    assert_eq!(bwe.update_viewer(2, &[101], 21, 2_500), vec![10]);
    assert_eq!(bwe.effective_for((2, 101)), Some(2_500));

    // All viewers leave -> cleared (None) and map cleaned up.
    assert_eq!(bwe.remove_viewer(2, &[101], 21), vec![10]);
    assert_eq!(bwe.effective_for((2, 101)), Some(4_000));
    assert_eq!(bwe.remove_viewer(2, &[101], 20), vec![10]);
    assert_eq!(bwe.effective_for((2, 101)), Some(6_000));
    assert_eq!(bwe.remove_viewer(2, &[101], 22), vec![10]);
    assert_eq!(bwe.effective_for((2, 101)), None);
    assert!(bwe.viewers.is_empty());
    bwe.unregister_publisher(2, 101, 10);
    assert!(bwe.publishers.is_empty());
}

/// The rc.4 `effective_for` body (a sorted `Vec` per call).
fn effective_bwe_reference(values: &[u32]) -> Option<u32> {
    if values.is_empty() {
        return None;
    }
    let mut vals = values.to_vec();
    vals.sort_unstable();
    let n = vals.len();
    if n == 1 {
        return Some(vals[0]);
    }
    let m = (n - 2) / 2;
    vals.iter()
        .enumerate()
        .find_map(|(i, &v)| {
            let other_median = if i <= m { vals[m + 1] } else { vals[m] };
            (u64::from(v).saturating_mul(2) >= u64::from(other_median)).then_some(v)
        })
        .or_else(|| vals.last().copied())
}

#[test]
fn effective_bwe_stack_and_heap_paths_match_the_reference() {
    let mut state = 0x2545_F491_4F6C_DD1D_u64;
    let mut next = move |bound: u64| {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state.wrapping_mul(0x9E37_79B9_7F4A_7C15) % bound
    };
    assert_eq!(effective_bwe(std::iter::empty(), 0), None);
    for n in 1..=48usize {
        for _ in 0..64 {
            // Mostly healthy links with some slow outliers and ties.
            let values: Vec<u32> = (0..n)
                .map(|_| match next(4) {
                    0 => 150 + next(1_000) as u32,
                    1 => 4_000,
                    _ => 2_000 + next(8_000) as u32,
                })
                .collect();
            let expected = effective_bwe_reference(&values);
            assert_eq!(effective_bwe(values.iter().copied(), n), expected, "n={n}");
            // The heap path gives the same answer for the same viewers.
            assert_eq!(effective_bwe_in(&mut values.clone()), expected, "n={n}");
        }
    }
    // Through `TrackBwe`: the last stack-sized room and the first heap one.
    for viewers in [BWE_STACK_VIEWERS, BWE_STACK_VIEWERS + 1] {
        let mut bwe = TrackBwe::default();
        let mut values = Vec::new();
        for viewer in 0..viewers as u64 {
            let kbps = if viewer % 5 == 0 {
                600
            } else {
                3_000 + 97 * viewer as u32
            };
            bwe.update_viewer(4, &[7], 100 + viewer, kbps);
            values.push(kbps.max(MIN_BWE_FEEDBACK_KBPS));
        }
        assert_eq!(bwe.effective_for((4, 7)), effective_bwe_reference(&values));
    }
}

#[test]
fn control_commands_are_delivered_while_the_datagram_queue_is_saturated() {
    let (control_tx, mut control_rx) = mpsc::channel(CONTROL_QUEUE);
    let (datagram_tx, mut datagram_rx) = mpsc::channel(DATAGRAM_QUEUE);
    let (media_tx, _media_rx) = mpsc::channel(COMMAND_QUEUE);
    let shard = ShardHandle {
        control: control_tx,
        datagram: datagram_tx,
        media: media_tx,
    };
    let source: SocketAddr = "192.0.2.1:5000".parse().unwrap();
    // A media burst larger than the datagram queue: the excess is dropped.
    let accepted = (0..DATAGRAM_QUEUE + 500)
        .filter(|_| route_datagram(&shard, source, Bytes::from_static(&[0x80; 1200])))
        .count();
    assert_eq!(accepted, DATAGRAM_QUEUE);
    // Every rate signal and session command still fits.
    for id in 0..CONTROL_QUEUE as u64 - 1 {
        shard
            .control
            .try_send(ControlCmd::ViewerBwe { id })
            .unwrap_or_else(|_| panic!("ViewerBwe {id} dropped behind datagrams"));
    }
    shard
        .control
        .try_send(ControlCmd::Close { id: 99 })
        .unwrap_or_else(|_| panic!("Close dropped behind datagrams"));
    for id in 0..CONTROL_QUEUE as u64 - 1 {
        assert!(matches!(
            control_rx.try_recv(),
            Ok(ControlCmd::ViewerBwe { id: got }) if got == id
        ));
    }
    assert!(matches!(
        control_rx.try_recv(),
        Ok(ControlCmd::Close { id: 99 })
    ));
    assert!(control_rx.try_recv().is_err());
    assert_eq!(datagram_rx.try_recv().unwrap().source, source);
}

#[test]
fn demux_route_cache_follows_every_route_change() {
    let shared = PeerShards::default();
    let mut cache = PeerRouteCache::default();
    let a: SocketAddr = "192.0.2.1:5000".parse().unwrap();
    let b: SocketAddr = "192.0.2.2:5000".parse().unwrap();
    assert_eq!(cache.route(&shared, a), None);
    shared.insert(a, 1);
    assert_eq!(cache.route(&shared, a), Some(1));
    // Rewriting the same route keeps the cache valid.
    let generation = shared.generation.load(Ordering::Acquire);
    shared.insert(a, 1);
    assert_eq!(shared.generation.load(Ordering::Acquire), generation);
    // A session on another shard claims the address (NAT port reuse).
    shared.insert(a, 3);
    assert_eq!(cache.route(&shared, a), Some(3));
    // The old shard's removal does not take the new owner's route away.
    shared.remove_owned(&[a], 1);
    assert_eq!(cache.route(&shared, a), Some(3));
    shared.insert(b, 2);
    assert_eq!(cache.route(&shared, b), Some(2));
    shared.remove_owned(&[a, b], 3);
    assert_eq!(cache.route(&shared, a), None);
    assert_eq!(cache.route(&shared, b), Some(2));
    // The cache stays bounded.
    for port in 0..(PEER_ROUTE_CACHE as u16 + 10) {
        let source = SocketAddr::from(([198, 51, 100, 1], 10_000 + port));
        shared.routes.write().unwrap().insert(source, 0);
        assert_eq!(cache.route(&shared, source), Some(0));
    }
    assert!(cache.routes.len() <= PEER_ROUTE_CACHE);
}

#[test]
fn pending_guard_evicts_oldest_unconnected_at_cap_and_cleans_up() {
    let map: PendingMap = Arc::default();
    let k1 = PendingKey::Member(1);
    let k2 = PendingKey::Member(2);
    let (g1, e1) = PendingGuard::acquire_or_evict(&map, k1, 10, 0, 2);
    assert!(e1.is_empty());
    let (g2, e2) = PendingGuard::acquire_or_evict(&map, k1, 11, 1, 2);
    assert!(e2.is_empty());
    // 3rd offer for member 1 evicts oldest (id=10, shard=0) instead of refusing.
    let (g3, e3) = PendingGuard::acquire_or_evict(&map, k1, 12, 2, 2);
    assert_eq!(e3, vec![(0, 10)]);
    assert!(g1.is_evicted());
    assert!(!g2.is_evicted());
    assert!(!g3.is_evicted());
    // Another member is unaffected.
    let (g4, e4) = PendingGuard::acquire_or_evict(&map, k2, 20, 0, 2);
    assert!(e4.is_empty());
    drop((g1, g2, g3, g4));
    assert!(map.lock().unwrap().is_empty());
}

#[test]
fn ufrag_guard_removes_entry_on_drop_unless_disarmed() {
    let map: Arc<RwLock<HashMap<String, usize>>> = Arc::default();
    {
        let _dropped = UfragGuard::insert(map.clone(), Some("cancelme".into()), 1);
        assert_eq!(map.read().unwrap().get("cancelme").copied(), Some(1));
    }
    assert!(!map.read().unwrap().contains_key("cancelme"));
    {
        let mut kept = UfragGuard::insert(map.clone(), Some("keepme".into()), 2);
        kept.disarm();
    }
    assert_eq!(map.read().unwrap().get("keepme").copied(), Some(2));
}

#[test]
fn outgoing_queue_delay_ignores_most_recent_keyframe_and_drains_on_rtp_tx() {
    let t0 = Instant::now();
    let mut out = Outgoing {
        mid: Mid::from("v"),
        pt: Pt::from(96),
        order: Order::new(Kind::Video),
        codec: Codec::Vp8,
        last_request: None,
        watch_kf_in_flight: false,
        av1_seq_hdr: None,
        tx_ssrc: Some(42),
        tx_rtx_ssrc: None,
        inflight: VecDeque::new(),
        last_keyframe_sent_at: None,
        burst_repaired_at: None,
        last_keyframe_drained_at: None,
        last_keyframe_bytes: 0,
        shedding: false,
        last_shed_keyframe: None,
        sample: Default::default(),
        diag: TxDiagCounters::default(),
    };
    let rate_kbps = 20_000;
    // 400 KB 4K keyframe at 20 Mbps -> 200 ms drain budget.
    out.inflight.push_back(InflightFrame {
        enqueued_at: t0,
        rtp_time: 1000,
        keyframe: true,
        bytes: 400_000,
    });
    assert_eq!(
        out.non_keyframe_queue_delay(t0 + Duration::from_millis(400), rate_kbps),
        Duration::ZERO
    );
    // A delta queued behind the in-flight 4K keyframe does NOT trigger false
    // congestion while the keyframe is within its drain budget (200 ms).
    out.inflight.push_back(InflightFrame {
        enqueued_at: t0 + Duration::from_millis(33),
        rtp_time: 4000,
        keyframe: false,
        bytes: 20_000,
    });
    assert_eq!(
        out.non_keyframe_queue_delay(t0 + Duration::from_millis(100), rate_kbps),
        Duration::ZERO
    );
    assert_eq!(
        out.non_keyframe_queue_delay(t0 + Duration::from_millis(200), rate_kbps),
        Duration::ZERO
    );
    // Once the keyframe exceeds its drain budget (stalled link), delay accrues.
    assert_eq!(
        out.non_keyframe_queue_delay(t0 + Duration::from_millis(300), rate_kbps),
        Duration::from_millis(100)
    );
    // Transmitting non-marker packets of the keyframe leaves both inflight.
    out.on_rtp_transmitted(1000, false, t0 + Duration::from_millis(160), rate_kbps);
    assert_eq!(out.inflight.len(), 2);
    // Transmitting marker packet of the keyframe pops only the keyframe and
    // baselines trailing deltas from the drain completion time (160 ms).
    out.on_rtp_transmitted(1000, true, t0 + Duration::from_millis(160), rate_kbps);
    assert_eq!(out.inflight.len(), 1);
    assert!(!out.is_media_queue_drained());
    assert_eq!(
        out.non_keyframe_queue_delay(t0 + Duration::from_millis(160), rate_kbps),
        Duration::ZERO
    );
    assert_eq!(
        out.non_keyframe_queue_delay(t0 + Duration::from_millis(220), rate_kbps),
        Duration::from_millis(60)
    );
    // Post-keyframe shed threshold grants brief VBV recovery grace.
    assert_eq!(
        out.shed_threshold(t0 + Duration::from_millis(220)),
        MAX_PACER_QUEUE_AGE + POST_KEYFRAME_SHED_GRACE
    );
    assert_eq!(
        out.shed_threshold(t0 + Duration::from_millis(800)),
        MAX_PACER_QUEUE_AGE
    );
    // Transmitting marker packet of the delta drains the media queue.
    out.on_rtp_transmitted(4000, true, t0 + Duration::from_millis(220), rate_kbps);
    assert!(out.is_media_queue_drained());

    // A GOP or another viewer can deliver keyframes while we are stalled.
    out.inflight.push_back(InflightFrame {
        enqueued_at: t0, rtp_time: 7000, keyframe: false, bytes: 10_000,
    });
    out.order.started = true;
    assert!(!out.shed(t0, Duration::from_millis(49), false, true));
    assert!(out.shed(t0, BWE_CONGESTION_QUEUE_DELAY, false, true));
    out.shedding = false;
    out.order.started = true;
    // At 500ms only 340ms counts since the previous 4K keyframe drained.
    let early = t0 + Duration::from_millis(500);
    assert!(!out.shed(early, out.non_keyframe_queue_delay(early, rate_kbps), false, false));
    for ms in [600, 1100, 1600] {
        let now = t0 + Duration::from_millis(ms);
        let delay = out.non_keyframe_queue_delay(now, rate_kbps);
        assert!(out.shed(now, delay, true, false));
        assert!(out.shed(now, delay, false, false));
        assert!(!out.order.started);
        assert!(!out.recovery_due(now));
        assert_eq!(out.inflight.len(), 1);
    }
    let now = t0 + Duration::from_secs(2);
    out.on_rtp_transmitted(7000, true, now, rate_kbps);
    assert!(out.recovery_due(now));
    out.last_shed_keyframe = Some(now);
    assert!(!out.recovery_due(now));
    assert!(out.recovery_due(now + SHED_KEYFRAME_INTERVAL));
    assert!(out.shed(now, Duration::ZERO, false, false));
    assert!(!out.shed(now, Duration::ZERO, true, false));
    assert!(out.shedding, "wait for the actual writer to accept the keyframe");
    out.shedding = false;
    let repaired = now + SHED_KEYFRAME_INTERVAL;
    assert!(!out.shed(repaired, Duration::from_millis(49), false, false));
    assert!(out.shed(repaired, BWE_CONGESTION_QUEUE_DELAY, false, false));
    assert_eq!(out.shed_threshold(repaired + 2 * SHED_KEYFRAME_INTERVAL), MAX_PACER_QUEUE_AGE);
}

#[test]
fn bwe_is_enabled_only_when_watching_video_without_watched_audio() {
    let video_watch = TrackMap {
        mid: "0".into(),
        track: 1,
        generation: None,
        direction: Direction::Watch,
        kind: Kind::Video,
        codec: Some(Codec::Vp8),
        audio_source: None,
    };
    let audio_watch = TrackMap {
        mid: "1".into(),
        track: 2,
        generation: None,
        direction: Direction::Watch,
        kind: Kind::Audio,
        codec: Some(Codec::Opus),
        audio_source: None,
    };
    let audio_pub = TrackMap {
        mid: "2".into(),
        track: 3,
        generation: None,
        direction: Direction::Publish,
        kind: Kind::Audio,
        codec: Some(Codec::Opus),
        audio_source: Some(AudioSource::Microphone),
    };
    let sem = Arc::new(Semaphore::new(4));
    let s_video_only = Session::new(
        1, 2, sem.clone().try_acquire_owned().unwrap(), None,
        std::slice::from_ref(&video_watch), "", None, Some(30_000),
    );
    assert!(s_video_only.bwe_enabled);
    assert_eq!(s_video_only.bwe_desired_kbps, 45_000);
    assert_eq!(s_video_only.send_buffer_video, video_send_buffer_size(Some(30_000)));
    assert!(s_video_only.send_buffer_video >= 2000);

    let s_mixed_watch = Session::new(
        2, 2, sem.clone().try_acquire_owned().unwrap(), None,
        &[audio_watch, video_watch.clone()], "", None, Some(30_000),
    );
    assert!(!s_mixed_watch.bwe_enabled);

    let s_pub_audio_watch_video = Session::new(
        3, 2, sem.try_acquire_owned().unwrap(), None,
        &[audio_pub, video_watch], "", None, None,
    );
    assert!(s_pub_audio_watch_video.bwe_enabled);
    assert_eq!(s_pub_audio_watch_video.bwe_initial_kbps, DEFAULT_BWE_INITIAL_KBPS);
    assert_eq!(s_pub_audio_watch_video.bwe_desired_kbps, DEFAULT_BWE_DESIRED_KBPS);
    assert!(s_pub_audio_watch_video.bwe_initial_kbps >= 20_000);
}

// Simulated clocks keep NACK backoff and network jitter out of the
// segment-count check. Do not send RTCP back once media starts.
#[test]
fn whole_frame_loss_unblocks_on_complete_pictures_before_the_nack_timeout() {
    let mut browser = str0m::RtcConfig::new()
        .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
        .clear_codecs()
        .enable_vp8(true)
        .build(Instant::now());
    let src = "127.0.0.1:31000".parse().unwrap();
    let dst = "127.0.0.1:31001".parse().unwrap();
    browser.add_local_candidate(Candidate::host(src, "udp").unwrap());
    let mut api = browser.sdp_api();
    let mid = api.add_media(MediaKind::Video, Flow::SendOnly, None, None, None);
    let (offer, pending) = api.apply().unwrap();
    let tracks = [TrackMap {
        mid: mid.to_string(),
        track: 21,
        generation: None,
        direction: Direction::Publish,
        kind: Kind::Video,
        codec: Some(Codec::Vp8),
        audio_source: None,
    }];
    let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    let mut host = Session::new(1, 2, permit, None, &tracks, &offer.to_sdp_string(), None, None);
    let answer = host.negotiate(dst, offer, &tracks, None).unwrap();
    let reply = str0m::change::SdpAnswer::from_sdp_string(&answer).unwrap();
    browser.sdp_api().accept_answer(pending, reply).unwrap();
    let mut now = Instant::now();
    let mut sent = 0u8;
    let mut got_first = false;
    let mut dropped = false;
    let mut settle = 0;
    for _ in 0..2000 {
        now += Duration::from_millis(1);
        browser.handle_input(Input::Timeout(now)).unwrap();
        host.rtc.handle_input(Input::Timeout(now)).unwrap();
        if browser.is_connected() && host.rtc.is_connected() && sent < 17 {
            let writer = browser.writer(mid).unwrap();
            let pt = writer.payload_params().find(|p| p.spec().codec == SdpCodec::Vp8).unwrap().pt();
            let mut data = vec![0x50, 0x2a, 0, 0x9d, 1, 0x2a, 0x40, 1, 0xf0, 0, sent];
            data.resize(64, 0);
            sent += 1;
            writer.write(pt, now, MediaTime::from_90khz(u64::from(sent) * 1500), data).unwrap();
        }
        for forward in [true, false] {
            let (from, to) = if forward { (&mut browser, &mut host.rtc) } else { (&mut host.rtc, &mut browser) };
            loop {
                match from.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Transmit(t) => {
                        if !forward && sent > 0 {
                            continue;
                        }
                        if forward && sent > 0 && t.contents[0] & 0xc0 == 0x80
                            && !(192..=223).contains(&t.contents[1]) && got_first && !dropped
                        {
                            dropped = true;
                            continue;
                        }
                        to.handle_input(Input::Receive(now, Receive {
                            proto: Protocol::Udp,
                            source: t.source,
                            destination: t.destination,
                            contents: t.contents.as_ref().try_into().unwrap(),
                        })).unwrap();
                    }
                    Output::Event(Event::MediaData(data)) if !forward => {
                        if got_first {
                            assert!(dropped);
                            assert_eq!(sent, 17);
                            assert_eq!(data.data[10], 2);
                            assert!(!data.contiguous);
                            return;
                        }
                        assert_eq!(data.data[10], 0);
                        got_first = true;
                    }
                    _ => {}
                }
            }
        }
        if sent == 17 {
            settle += 1;
            if settle >= 30 {
                break;
            }
        }
    }
    panic!("whole-frame gap still blocked after 15 complete frames: sent={sent}, first={got_first}, dropped={dropped}");
}

#[test]
fn video_send_buffers_scale_for_4k_rates() {
    assert_eq!(video_send_buffer_size(Some(4_000)), 1024);
    assert!(video_send_buffer_size(Some(20_000)) >= 1500);
    assert!(video_send_buffer_size(Some(30_000)) >= 2400);
    assert_eq!(video_send_buffer_size(None), 2048);
}

#[test]
fn stun_ufrag_extraction_reads_local_prefix_and_ignores_non_stun() {
    // Minimal STUN Binding Request with USERNAME = "abcd:efgh".
    let mut pkt = vec![
        0x00, 0x01, 0x00, 0x10, // type=Binding Request, len=16
        0x21, 0x12, 0xa4, 0x42, // magic cookie
        1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, // txn id
        0x00, 0x06, 0x00, 0x09, // USERNAME, len=9
    ];
    pkt.extend_from_slice(b"abcd:efgh\0\0\0"); // padded to 12 bytes (16 total with 4-byte hdr)
    assert_eq!(extract_stun_local_ufrag(&pkt), Some("abcd"));
    // RTP packet (first 2 bits = 0b10) is ignored.
    assert_eq!(extract_stun_local_ufrag(&[0x80; 32]), None);
    // SDP extraction.
    assert_eq!(
        extract_ice_ufrag_from_sdp("v=0\r\na=ice-ufrag:myufrag\r\na=ice-pwd:secret\r\n").as_deref(),
        Some("myufrag")
    );
}

#[test]
fn sdp_sections_require_unidirectional_media_with_mids() {
    let sdp = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:0\r\na=sendonly\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:1\r\na=recvonly\r\n";
    assert_eq!(
        sdp_sections(sdp),
        Some(vec![
            ("0".into(), Kind::Audio, Direction::Publish),
            ("1".into(), Kind::Video, Direction::Watch)
        ])
    );
    assert_eq!(sdp_sections(&sdp.replace("a=sendonly", "a=sendrecv")), None);
    assert_eq!(sdp_sections(&sdp.replace("a=mid:1\r\n", "")), None);
    assert_eq!(
        sdp_sections("v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:0\r\n"),
        None
    );
}

#[test]
fn video_playout_needs_recent_clean_feedback_and_releases_a_sticky_limit() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let mut p = VideoPlayout::default();
    assert_eq!(p.max_ms(start), None);
    for i in 0..=20 {
        p.observe(at(i * 100), at(i * 100), Some(36), Some(0.0), false);
    }
    assert_eq!(p.max_ms(at(2000)), None);
    for i in 21..=40 {
        p.observe(at(i * 100), at(i * 100), Some(25), Some(0.0), false);
    }
    assert_eq!(p.max_ms(at(4000)), None);
    p.observe(at(4100), at(4100), Some(25), Some(0.0), false);
    assert_eq!(p.max_ms(at(4100)), Some(0));
    p.observe(at(4200), at(4200), Some(40), Some(0.0), false);
    assert_eq!(p.max_ms(at(4200)), Some(0));
    p.observe(at(4300), at(4300), None, Some(0.0), false);
    p.observe(at(4400), at(4400), Some(12), None, false);
    assert_eq!(p.max_ms(at(4400)), Some(0));
    assert_eq!(p.max_ms(at(4701)), Some(50));
    p.observe(at(5000), at(5000), Some(12), Some(0.0), false);
    assert_eq!(p.max_ms(at(5000)), Some(50));
    for (i, (rtt, loss, busy)) in [
        (Some(12), Some(0.001), false),
        (Some(85), Some(0.0), false),
        (Some(12), Some(0.0), true),
    ].into_iter().enumerate() {
        let t = 5000 + i as u64 * 3000;
        for n in 0..=20 {
            p.observe(at(t + n * 100), at(t + n * 100), Some(12), Some(0.0), false);
        }
        assert_eq!(p.max_ms(at(t + 2000)), Some(0));
        p.observe(at(t + 2100), at(t + 2100), rtt, loss, busy);
        assert_eq!(p.max_ms(at(t + 2100)), Some(50));
    }
    assert_eq!(p.max_ms(at(17_000)), Some(40_950));
}

#[test]
fn light_loss_on_a_short_path_keeps_repair_room_only_while_proven() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    for (rtt, loss, busy, fresh) in [
        (25, 0.006, false, true),
        (25, 0.001, true, true),
        (85, 0.001, false, true),
        (25, 0.001, false, false),
    ] {
        let mut p = VideoPlayout::default();
        for i in 0..=20 {
            let t = at(i * 100);
            p.observe(t, t, Some(25), Some(0.002), false);
        }
        assert_eq!(p.max_ms(at(2000)), None);
        for i in 21..=41 {
            let t = at(i * 100);
            p.observe(t, t, Some(25), Some(0.0), false);
        }
        assert_eq!(p.max_ms(at(4100)), Some(0));
        for i in 42..=100 {
            let t = at(i * 100);
            p.observe(t, t, Some(if i % 2 == 0 { 30 } else { 51 }), Some(0.002), false);
            assert_eq!(p.max_ms(t), Some(if i < 81 { 50 } else { 30 }));
        }
        let t = at(10_600);
        p.observe(t, if fresh { t } else { at(10_000) }, Some(rtt), Some(loss), busy);
        assert_eq!(p.max_ms(t), Some(40_950));
        p.observe(at(10_700), at(10_700), Some(25), Some(0.001), false);
        assert_eq!(p.max_ms(at(10_700)), Some(40_950));
        for i in 108..=128 {
            let t = at(i * 100);
            p.observe(t, t, Some(25), Some(0.0), false);
        }
        assert_eq!(p.max_ms(at(12_800)), Some(0));
    }
}

#[test]
fn video_playout_uses_recent_short_feedback_without_latching_moderate_delay() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let mut p = VideoPlayout::default();
    for i in 0..=20 {
        let t = at(i * 100);
        let rtt = [25, 45, 54, 50, 37][i as usize % 5];
        p.observe(t, t, Some(rtt), Some(0.0), false);
    }
    assert_eq!(p.max_ms(at(2000)), Some(0));
    for i in 21..=27 {
        let t = at(i * 100);
        p.observe(t, t, Some(55), Some(0.0), false);
    }
    // The short sample aged out. Two more elevated readings confirmed
    // the increase, despite fresh and lossless incoming traffic.
    assert_eq!(p.max_ms(at(2700)), Some(50));
    for i in 28..=70 {
        let t = at(i * 100);
        p.observe(t, t, Some(50), Some(0.0), false);
    }
    assert_eq!(p.max_ms(at(7000)), Some(40_950));
}

#[test]
fn video_playout_confirms_moderate_rtt_but_never_extends_a_blackout() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let clean = || {
        let mut p = VideoPlayout::default();
        for i in 0..=20 {
            let t = at(i * 100);
            p.observe(t, t, Some(12), Some(0.0), false);
        }
        assert_eq!(p.max_ms(at(2000)), Some(0));
        p
    };
    let mut p = clean();
    for (ms, rtt) in [(2100, 46), (2200, 9), (2300, 79)] {
        p.observe(at(ms), at(ms), Some(rtt), Some(0.0), false);
        assert_eq!(p.max_ms(at(ms)), Some(0));
    }
    p.observe(at(2400), at(2400), Some(46), Some(0.0), false);
    assert_eq!(p.max_ms(at(2400)), Some(50));

    let mut p = clean();
    for ms in (2100..=2500).step_by(100) {
        p.observe(at(ms), at(2000), Some(12), Some(0.0), false);
        assert_eq!(p.max_ms(at(ms)), Some(0));
    }
    assert_eq!(p.max_ms(at(2501)), Some(50));
    p.observe(at(2600), at(2000), Some(12), Some(0.0), false);
    p.observe(at(2700), at(2700), Some(12), Some(0.0), false);
    assert_eq!(p.max_ms(at(2700)), Some(50));
}

#[test]
fn hevc_negotiates_for_both_publishing_and_watching() {
    for (direction, flow) in [
        (Direction::Publish, Flow::SendOnly),
        (Direction::Watch, Flow::RecvOnly),
    ] {
        let mut browser = str0m::RtcConfig::new()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .clear_codecs()
            .set_extension(6, str0m::rtp::Extension::PlayoutDelay)
            .enable_h265(true)
            .build(Instant::now());
        let addr = "127.0.0.1:9000".parse().unwrap();
        browser.add_local_candidate(Candidate::host(addr, "udp").unwrap());
        let mut api = browser.sdp_api();
        let mid = api.add_media(MediaKind::Video, flow, None, None, None);
        let (offer, pending) = api.apply().unwrap();
        let tracks = [TrackMap {
            mid: mid.to_string(),
            track: 1,
            generation: None,
            direction,
            kind: Kind::Video,
            codec: Some(Codec::H265),
            audio_source: None,
        }];
        let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
        let mut session = Session::new(1, 2, permit, None, &tracks, &offer.to_sdp_string(), None, None);
        let answer = session.negotiate(addr, offer, &tracks, None).unwrap();
        assert!(answer.to_lowercase().contains(" h265/90000"), "{answer}");
        assert_eq!(
            answer.contains("a=extmap:6 http://www.webrtc.org/experiments/rtp-hdrext/playout-delay"),
            matches!(direction, Direction::Watch),
            "{answer}"
        );
        let reply = str0m::change::SdpAnswer::from_sdp_string(&answer).unwrap();
        browser.sdp_api().accept_answer(pending, reply).unwrap();
    }
}

#[test]
fn h264_level_52_offer_negotiates_all_profiles_and_packetization_modes() {
    let mut config = str0m::RtcConfig::new()
        .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
        .clear_codecs();
    for (i, profile) in [0x640034, 0x4d0034, 0x42e034, 0x420034]
        .into_iter()
        .enumerate()
    {
        for mode in [false, true] {
            let pt = 96 + i as u8 * 4 + u8::from(mode) * 2;
            config
                .codec_config()
                .add_h264(pt.into(), Some((pt + 1).into()), mode, profile);
        }
    }
    let mut browser = config.build(Instant::now());
    let addr = "127.0.0.1:9000".parse().unwrap();
    browser.add_local_candidate(Candidate::host(addr, "udp").unwrap());
    let mut api = browser.sdp_api();
    let mid = api.add_media(MediaKind::Video, Flow::SendOnly, None, None, None);
    let (offer, _) = api.apply().unwrap();
    let tracks = [TrackMap {
        mid: mid.to_string(),
        track: 1,
        generation: None,
        direction: Direction::Publish,
        kind: Kind::Video,
        codec: Some(Codec::H264),
        audio_source: None,
    }];
    let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    let mut session = Session::new(1, 2, permit, None, &tracks, &offer.to_sdp_string(), None, None);
    let answer = session.negotiate(addr, offer, &tracks, None).unwrap();
    for profile in ["640034", "4d0034", "42e034", "420034"] {
        for mode in [0, 1] {
            assert!(
                answer
                    .lines()
                    .any(|line| line.contains(&format!("profile-level-id={profile}"))
                        && line.contains(&format!("packetization-mode={mode}"))),
                "{answer}"
            );
        }
    }
}

#[test]
fn sdp_tuning_inserts_vp8_fmtp_before_candidates_in_the_last_section() {
    let tracks = [TrackMap {
        mid: "1".into(),
        track: 1,
        generation: None,
        direction: Direction::Publish,
        kind: Kind::Video,
        codec: Some(Codec::Vp8),
        audio_source: None,
    }];
    let lines = [
        "v=0",
        "m=audio 9 UDP/TLS/RTP/SAVPF 111",
        "a=mid:0",
        "a=rtpmap:111 opus/48000/2",
        "m=video 9 UDP/TLS/RTP/SAVPF 96",
        "a=mid:1",
        "a=rtpmap:96 VP8/90000",
        "a=candidate:1 1 UDP 1 127.0.0.1 9000 typ host",
        "a=end-of-candidates",
        "",
        "",
    ];
    for eol in ["\r\n", "\n"] {
        let tuned = tune_sdp(&lines.join(eol), &tracks, None);
        assert!(tuned.ends_with("\r\n"));
        let mut expected = lines[..9].to_vec();
        expected.insert(5, "b=AS:100000");
        expected.insert(8, "a=fmtp:96 x-google-start-bitrate=8000;x-google-min-bitrate=150;x-google-max-bitrate=100000");
        expected.push("");
        assert_eq!(tuned, expected.join("\r\n"));
    }
}

#[test]
fn sdp_tuning_sets_low_latency_voice_stereo_game_and_video_bitrate_hints() {
    let sdp = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:0\r\na=rtpmap:111 opus/48000/2\r\na=fmtp:111 minptime=10;useinbandfec=1\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:1\r\na=rtpmap:111 opus/48000/2\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:2\r\na=rtpmap:96 AV1/90000\r\na=fmtp:96 profile=0\r\n";
    let tracks = vec![
        TrackMap {
            mid: "0".into(),
            track: 1,
            generation: None,
            direction: Direction::Publish,
            kind: Kind::Audio,
            codec: Some(Codec::Opus),
            audio_source: Some(AudioSource::Microphone),
        },
        TrackMap {
            mid: "1".into(),
            track: 2,
            generation: None,
            direction: Direction::Publish,
            kind: Kind::Audio,
            codec: Some(Codec::Opus),
            audio_source: Some(AudioSource::Game { video_track: 3 }),
        },
        TrackMap {
            mid: "2".into(),
            track: 3,
            generation: None,
            direction: Direction::Publish,
            kind: Kind::Video,
            codec: Some(Codec::Av1),
            audio_source: None,
        },
    ];
    let tuned = tune_sdp(sdp, &tracks, None);
    assert!(tuned.contains("maxaveragebitrate=128000"));
    assert!(tuned.contains("stereo=1;sprop-stereo=1;maxaveragebitrate=192000"));
    assert!(tuned.contains("b=AS:100000\r\n"));
    assert!(tuned.contains("a=fmtp:96 profile=0;x-google-start-bitrate=8000;x-google-min-bitrate=150;x-google-max-bitrate=100000"));

    let budgeted = tune_sdp_with_ceiling(sdp, &tracks, Some(2_000), Some(2_000));
    assert!(budgeted.contains("b=AS:2000\r\n"));
    assert!(budgeted.contains("a=fmtp:96 profile=0;x-google-start-bitrate=2000;x-google-min-bitrate=150;x-google-max-bitrate=2000"));

    let tiny = tune_sdp_with_ceiling(sdp, &tracks, Some(2_000), Some(96));
    assert!(tiny.contains("x-google-start-bitrate=96;x-google-min-bitrate=96;x-google-max-bitrate=96"));

    let upgrade = tune_sdp_with_ceiling(sdp, &tracks, Some(2_000), Some(20_000));
    assert!(upgrade.contains("b=AS:20000\r\n"));
    assert!(upgrade.contains("x-google-start-bitrate=2000;x-google-min-bitrate=150;x-google-max-bitrate=20000"));

    let uhd = tune_sdp_with_ceiling(sdp, &tracks, Some(30_000), Some(30_000));
    assert!(uhd.contains("b=AS:30000\r\n"));
    assert!(uhd.contains("a=fmtp:96 profile=0;x-google-start-bitrate=30000;x-google-min-bitrate=150;x-google-max-bitrate=30000"));

    let high = tune_sdp(sdp, &tracks, Some(50_000));
    assert!(high.contains("b=AS:100000\r\n"));
    assert!(high.contains("a=fmtp:96 profile=0;x-google-start-bitrate=30000;x-google-min-bitrate=150;x-google-max-bitrate=100000"));
}

#[test]
fn av1_keyframe_normalizer_places_sequence_header_first_and_caches_it() {
    let td = [0x12u8, 0x00];
    let seq = [
        0x0au8, 0x0b, 0x00, 0x00, 0x00, 0x24, 0xc4, 0xff, 0xdf, 0x00, 0x68, 0x02, 0x10,
    ];
    // Metadata OBU (type 5): header = (5 << 3) | 2 = 0x2a, size = 3, body = [1, 2, 3].
    let meta = [0x2au8, 0x03, 0x01, 0x02, 0x03];
    // Frame OBU (type 6): header = (6 << 3) | 2 = 0x32, size = 4, body = [9, 8, 7, 6].
    let frame = [0x32u8, 0x04, 0x09, 0x08, 0x07, 0x06];

    // Normal fast path (TD + SeqHdr + Frame): zero-copy Borrowed, caches SeqHdr.
    let mut cache = None;
    let normal = [&td[..], &seq[..], &frame[..]].concat();
    let out = normalize_av1_keyframe(&normal, &mut cache);
    assert!(matches!(out, std::borrow::Cow::Borrowed(_)));
    assert_eq!(&*out, normal.as_slice());
    assert_eq!(cache.as_deref(), Some(&seq[..]));

    // HDR / metadata-first keyframe (TD + Metadata + SeqHdr + Frame): reorders SeqHdr first.
    let mut cache2 = None;
    let meta_first = [&td[..], &meta[..], &seq[..], &frame[..]].concat();
    let out2 = normalize_av1_keyframe(&meta_first, &mut cache2);
    assert!(matches!(out2, std::borrow::Cow::Owned(_)));
    assert_eq!(&*out2, [&seq[..], &td[..], &meta[..], &frame[..]].concat().as_slice());
    assert_eq!(cache2.as_deref(), Some(&seq[..]));

    // Subsequent keyframe missing SeqHdr (TD + Frame): prepends cached SeqHdr.
    let no_seq = [&td[..], &frame[..]].concat();
    let out3 = normalize_av1_keyframe(&no_seq, &mut cache2);
    assert!(matches!(out3, std::borrow::Cow::Owned(_)));
    assert_eq!(&*out3, [&seq[..], &td[..], &frame[..]].concat().as_slice());
}

#[test]
fn tune_sdp_preserves_stereo_opus_without_duplicates_for_watched_audio() {
    let sdp = "\
v=0\r\n\
o=- 1 1 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
a=mid:0\r\n\
a=recvonly\r\n\
a=rtpmap:111 opus/48000/2\r\n\
a=fmtp:111 minptime=10;useinbandfec=1;stereo=1;sprop-stereo=1;maxaveragebitrate=160000\r\n";
    let tracks = [TrackMap {
        mid: "0".into(),
        track: 7,
        generation: None,
        direction: Direction::Watch,
        kind: Kind::Audio,
        codec: Some(Codec::Opus),
        audio_source: None,
    }];
    let tuned = tune_sdp(sdp, &tracks, None);
    let fmtp = tuned
        .lines()
        .find(|l| l.starts_with("a=fmtp:111 "))
        .expect("opus fmtp line");
    assert_eq!(fmtp.matches("stereo=1").count(), 2); // `stereo=1` + `sprop-stereo=1`
    assert_eq!(fmtp.matches("sprop-stereo=1").count(), 1);
    assert_eq!(fmtp.matches("maxaveragebitrate=").count(), 1);
    assert!(fmtp.contains("maxaveragebitrate=192000"));
}

#[test]
fn quiet_estimate_survives_live_twcc_reports_but_not_silence() {
    let watch = TrackMap {
        mid: "0".into(),
        track: 1,
        generation: None,
        direction: Direction::Watch,
        kind: Kind::Video,
        codec: Some(Codec::H264),
        audio_source: None,
    };
    let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    let mut session = Session::new(1, 2, permit, None, &[watch], "", None, Some(20_000));
    session.watched_video_tracks.push(1);
    let start = Instant::now();
    let estimate = Bitrate::kbps(8_000);
    let stats = |seconds, loss| Event::PeerStats(str0m::stats::PeerStats {
        peer_bytes_rx: 0,
        peer_bytes_tx: 0,
        bytes_rx: 0,
        bytes_tx: 0,
        timestamp: start + Duration::from_secs(seconds),
        bwe_tx: Some(estimate),
        egress_loss_fraction: loss,
        ingress_loss_fraction: None,
        rtt: None,
        selected_candidate_pair: None,
    });
    session.event(stats(0, Some(0.0)));
    assert!(!session.bwe_dirty, "statistics must not invent an estimate");
    session.event(Event::EgressBitrateEstimate(BweKind::Twcc { estimate, can_probe: true }));
    assert!(std::mem::take(&mut session.bwe_dirty));
    let mut tracker = TrackBwe::default();
    for second in 1..=12 {
        // A stable estimate does not generate another bitrate event.
        session.event(stats(second, Some(0.0)));
        assert!(std::mem::take(&mut session.bwe_dirty), "no refresh at {second}s");
        let rate = session.viewer_bwe_kbps.unwrap();
        assert_eq!(rate, 8_000);
        tracker.viewers.entry((2, 1)).or_default()
            .insert(1, (rate, start + Duration::from_secs(second)));
        assert_eq!(tracker.fresh_for((2, 1), start + Duration::from_secs(second + 1)), Some(rate));
    }
    for second in 13..=16 {
        session.event(stats(second, None));
        assert!(!session.bwe_dirty, "a cached estimate is not live feedback");
    }
    assert_eq!(tracker.fresh_for((2, 1), start + Duration::from_secs(16)), None);
    session.event(Event::EgressBitrateEstimate(BweKind::Twcc { estimate, can_probe: false }));
    session.event(stats(17, Some(0.0)));
    assert!(!session.bwe_dirty);
}

#[test]
fn bwe_ignores_minor_twcc_jitter_and_discounts_only_real_congestion() {
    let video_watch = TrackMap {
        mid: "0".into(),
        track: 1,
        generation: None,
        direction: Direction::Watch,
        kind: Kind::Video,
        codec: Some(Codec::H264),
        audio_source: None,
    };
    let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    let mut session = Session::new(
        1, 2, permit, None,
        std::slice::from_ref(&video_watch), "", None, Some(20_000),
    );
    session.watched_video_tracks.push(1);
    let emit = |s: &mut Session, kbps: u64| {
        s.event(Event::EgressBitrateEstimate(BweKind::Twcc {
            estimate: Bitrate::kbps(kbps),
            can_probe: true,
        }));
    };
    // Initial healthy estimate: full rate reported.
    emit(&mut session, 20_000);
    assert_eq!(session.viewer_bwe_kbps, Some(20_000));
    // Minor 2% TWCC jitter on an empty queue must NOT ratchet down by 10%.
    emit(&mut session, 19_600);
    assert_eq!(session.viewer_bwe_kbps, Some(19_600));
    emit(&mut session, 19_200);
    assert_eq!(session.viewer_bwe_kbps, Some(19_200));
    // Real AIMD overuse (>5% drop, e.g. 15% drop to 16_000) DOES apply 0.9x headroom.
    emit(&mut session, 16_000);
    assert_eq!(session.viewer_bwe_kbps, Some(14_400));
}

#[test]
fn first_pli_bypass_enforces_one_second_floor_and_coalesces_rapid_repeats() {
    let config = str0m::RtcConfig::new()
        .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
        .clear_codecs()
        .enable_vp8(true);
    let mut browser = config.build(Instant::now());
    let addr = "127.0.0.1:9001".parse().unwrap();
    browser.add_local_candidate(Candidate::host(addr, "udp").unwrap());
    let mut api = browser.sdp_api();
    let pub_mid = api.add_media(MediaKind::Video, Flow::SendOnly, None, None, None);
    let watch_mid = api.add_media(MediaKind::Video, Flow::RecvOnly, None, None, None);
    let (offer, _) = api.apply().unwrap();
    let tracks = [
        TrackMap {
            mid: pub_mid.to_string(),
            track: 1,
            generation: None,
            direction: Direction::Publish,
            kind: Kind::Video,
            codec: Some(Codec::Vp8),
            audio_source: None,
        },
        TrackMap {
            mid: watch_mid.to_string(),
            track: 2,
            generation: None,
            direction: Direction::Watch,
            kind: Kind::Video,
            codec: Some(Codec::Vp8),
            audio_source: None,
        },
    ];
    let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    let mut session = Session::new(
        1, 2, permit, None, &tracks, &offer.to_sdp_string(), None, None,
    );
    session.negotiate(addr, offer, &tracks, Some(20_000)).unwrap();

    let t0 = Instant::now();
    // First PLI fires immediately and marks `pub_mid` in flight.
    session.request_keyframe(pub_mid, t0);
    assert_eq!(session.plis_sent, 1);
    assert_eq!(session.plis_coalesced, 0);
    assert!(session.publish_pli_in_flight.contains(&pub_mid));

    // A repeat PLI within 400 ms while the first is still unanswered is coalesced.
    session.request_keyframe(pub_mid, t0 + Duration::from_millis(100));
    assert_eq!(session.plis_sent, 1);
    assert_eq!(session.plis_coalesced, 1);

    // Loss -> clean keyframe -> new loss within 200 ms must STILL coalesce (no storm).
    session.publish_pli_in_flight.remove(&pub_mid);
    session.request_keyframe(pub_mid, t0 + Duration::from_millis(200));
    assert_eq!(session.plis_sent, 1);
    assert_eq!(session.plis_coalesced, 2);

    // Once >= 1 s has elapsed since the previous PLI and no PLI is in flight,
    // the next loss episode fires immediately.
    session.request_keyframe(pub_mid, t0 + Duration::from_secs(1));
    assert_eq!(session.plis_sent, 2);
    assert_eq!(session.plis_coalesced, 2);

    // Symmetric watch-side check: loss -> keyframe -> loss within 200 ms coalesces.
    let (kf_tx, mut kf_rx) = mpsc::channel(8);
    session.watch_control = Some(kf_tx);
    session.want_keyframe(2, t0, WatchRepair::OrderGap);
    assert_eq!(session.watch_kf_requests, 1);
    assert_eq!(kf_rx.try_recv().ok(), Some(2));
    // Clean keyframe arrives (`watch_kf_in_flight` cleared), then another loss 200 ms later.
    session.outgoing.get_mut(&2).unwrap().watch_kf_in_flight = false;
    session.want_keyframe(2, t0 + Duration::from_millis(200), WatchRepair::OrderGap);
    assert_eq!(session.watch_kf_requests, 1);
    assert!(kf_rx.try_recv().is_err());
    // After 1 s, the first-loss bypass fires again.
    session.want_keyframe(2, t0 + Duration::from_secs(1), WatchRepair::OrderGap);
    assert_eq!(session.watch_kf_requests, 2);
    assert_eq!(kf_rx.try_recv().ok(), Some(2));
}

#[tokio::test]
async fn publish_video_drops_stale_queued_frames_before_sending_and_bounds_stall_latency() {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().join("state");
    crate::identity::initialize(&state).unwrap();
    let client_dir = state.join("client");
    let server_cfg = crate::identity::server_config(&state).unwrap();
    let client_cfg = crate::identity::client_config(&client_dir).unwrap();
    let server = crate::transport::server("127.0.0.1:0".parse().unwrap(), server_cfg).unwrap();
    let addr = server.local_addr().unwrap();
    let client = crate::transport::client_bound("127.0.0.1:0".parse().unwrap(), client_cfg).unwrap();

    let (client_conn, server_conn) = tokio::try_join!(
        async {
            Ok::<_, anyhow::Error>(
                client.connect(addr, crate::identity::SERVER_NAME)?.await?,
            )
        },
        async {
            let incoming = server.accept().await.expect("incoming");
            Ok::<_, anyhow::Error>(incoming.await?)
        }
    )
    .unwrap();

    let (tx, rx) = mpsc::channel(PUBLISH_VIDEO_QUEUE);
    let (ctrl_tx, mut ctrl_rx) = mpsc::channel(32);
    let mid = Mid::from("0");
    let metrics: &'static crate::health::StreamMetrics = Box::leak(Box::default());

    // Pre-fill 5 already-stale frames (past FRAME_DEADLINE) and 1 fresh frame
    // before spawning `publish_video`. Only the fresh frame may cross QUIC.
    let stale_at = tokio::time::Instant::now()
        .checked_sub(FRAME_DEADLINE + Duration::from_millis(50))
        .unwrap_or_else(tokio::time::Instant::now);
    let make_frame = |seq: u8, tag: u8| {
        media::encode_video_codec(Codec::Vp8, 1, seq, u32::from(seq) * 3000, seq == 0, &[tag, 0xaa])
            .unwrap()
    };
    for seq in 0..5u8 {
        tx.try_send(PublishUnit {
            data: make_frame(seq, 0x01),
            enqueued_at: stale_at,
        })
        .unwrap();
    }
    tx.try_send(PublishUnit {
        data: make_frame(99, 0x77),
        enqueued_at: tokio::time::Instant::now(),
    })
    .unwrap();

    let pub_task = tokio::spawn(publish_video(
        client_conn,
        rx,
        7,
        mid,
        8,
        ctrl_tx,
        Some(metrics),
    ));

    // Only the fresh frame (seq 99) should be delivered on the server side.
    let mut recv = timeout(Duration::from_secs(2), server_conn.accept_uni())
        .await
        .expect("fresh frame stream")
        .unwrap();
    let raw = timeout(Duration::from_secs(2), recv.read_to_end(frame::MAX_FRAME))
        .await
        .unwrap()
        .unwrap();
    let decoded = media::decode(Bytes::from(raw)).unwrap();
    assert_eq!(decoded.sequence, 99, "stale queued frames must be dropped before sending");
    assert_eq!(metrics.snapshot().publish_in_flight_drops, 5);
    // One coalesced keyframe request for the stale-drop burst (not 5).
    assert!(matches!(
        ctrl_rx.try_recv(),
        Ok(ControlCmd::Keyframe { id: 7, mid: m }) if m == mid
    ));
    assert!(ctrl_rx.try_recv().is_err());

    // Now simulate a relay accept_uni() stall longer than FRAME_DEADLINE:
    // push 20 frames (exceeding the 8-stream uni credit window) while the
    // server does not call accept_uni() for 350 ms, then push a fresh frame
    // and resume reading. Frames enqueued before the stall must expire rather
    // than arriving late after the stall ends.
    for seq in 10..30u8 {
        let _ = tx.try_send(PublishUnit {
            data: make_frame(seq, 0x02),
            enqueued_at: tokio::time::Instant::now(),
        });
    }
    tokio::time::sleep(FRAME_DEADLINE + Duration::from_millis(120)).await;
    let fresh_seq = 200u8;
    tx.send(PublishUnit {
        data: make_frame(fresh_seq, 0x99),
        enqueued_at: tokio::time::Instant::now(),
    })
    .await
    .unwrap();

    let mut received_seqs = Vec::new();
    let read_until = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < read_until {
        match timeout(Duration::from_millis(150), server_conn.accept_uni()).await {
            Ok(Ok(mut stream)) => {
                if let Ok(Ok(bytes)) =
                    timeout(Duration::from_millis(200), stream.read_to_end(frame::MAX_FRAME)).await
                    && let Ok(unit) = media::decode(Bytes::from(bytes))
                {
                    received_seqs.push(unit.sequence);
                    if unit.sequence == fresh_seq {
                        break;
                    }
                }
            }
            _ => break,
        }
    }
    assert!(
        received_seqs.contains(&fresh_seq),
        "fresh frame after stall must arrive, got {received_seqs:?}"
    );
    // Pre-stall frames past the initial 8-stream window must NOT have been
    // buffered past FRAME_DEADLINE and delivered late after the stall.
    assert!(
        !received_seqs.iter().any(|&s| (18..30).contains(&s)),
        "queued frames from before the stall must not arrive late: {received_seqs:?}"
    );

    drop(tx);
    let _ = timeout(Duration::from_secs(2), pub_task).await;
    client.close(0u8.into(), b"done");
    server.close(0u8.into(), b"done");
}

#[test]
fn rate_aware_in_flight_slots_and_stream_metrics_work() {
    assert_eq!(video_in_flight_slots(None), VIDEO_IN_FLIGHT);
    assert_eq!(video_in_flight_slots(Some(10_000)), 24);
    assert_eq!(video_in_flight_slots(Some(30_000)), 40);
    assert_eq!(video_in_flight_slots(Some(100_000)), MAX_VIDEO_IN_FLIGHT);

    assert_eq!(crate::relay::in_flight_slots(None, 1), 24);
    assert_eq!(crate::relay::in_flight_slots(Some(10_000), 1), 16);
    assert_eq!(crate::relay::in_flight_slots(Some(20_000), 1), 32);
    assert_eq!(crate::relay::in_flight_slots(Some(30_000), 1), 48);
    assert_eq!(crate::relay::in_flight_slots(Some(50_000), 1), 64);
    assert_eq!(crate::relay::in_flight_slots(Some(10_000), 2), 32);

    let m = crate::health::StreamMetrics::default();
    m.set_remb_kbps(25_000);
    m.set_host_target_kbps(30_000);
    m.set_viewer_bwe_kbps(24_000, 25_500);
    m.record_queue_delay_ms(42);
    m.record_queue_delay_ms(18);
    m.inc_watch_shed_events();
    m.inc_watch_shed_frames();
    m.inc_publish_queue_drops();
    m.inc_publish_in_flight_drops();
    m.inc_relay_read_drops();
    m.inc_relay_full_drops();
    m.inc_relay_delivery_drops();
    m.inc_watch_queue_drops();
    m.inc_watch_order_gaps();
    m.inc_publish_plis_sent();
    m.inc_publish_plis_coalesced();
    m.inc_watch_keyframe_requests();
    let s = m.snapshot();
    assert_eq!(s.remb_kbps, 25_000);
    assert_eq!(s.host_target_kbps, 30_000);
    assert_eq!(s.viewer_bwe_kbps, 24_000);
    assert_eq!(s.viewer_bwe_raw_kbps, 25_500);
    assert_eq!(s.queue_delay_ms, 18);
    assert_eq!(s.max_queue_delay_ms, 42);
    // Multiple dashboards cannot erase each other's peak.
    assert_eq!(m.snapshot().max_queue_delay_ms, 42);
    m.record_queue_delay_ms(7);
    assert_eq!(m.snapshot().max_queue_delay_ms, 42);
    assert_eq!(s.shed_events, 1);
    assert_eq!(s.shed_frames, 1);
    assert_eq!(s.publish_queue_drops, 1);
    assert_eq!(s.publish_in_flight_drops, 1);
    assert_eq!(s.relay_read_drops, 1);
    assert_eq!(s.relay_full_drops, 1);
    assert_eq!(s.relay_delivery_drops, 1);
    assert_eq!(s.watch_queue_drops, 1);
    assert_eq!(s.watch_order_gaps, 1);
    assert_eq!(s.publish_plis_sent, 1);
    assert_eq!(s.publish_plis_coalesced, 1);
    assert_eq!(s.watch_keyframe_requests, 1);
}

#[test]
fn burst_loss_skips_duplicate_request_after_post_gap_keyframe_and_preserves_older_loss() {
    let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    let mut session = Session::new(0, 2, permit, None, &[], "", None, None);
    let (control, mut requests) = mpsc::channel(10);
    session.watch_control = Some(control);
    session.bwe_enabled = true;
    session.watched_video_tracks.push(21);
    session.outgoing.insert(21, video_outgoing(Mid::from("a")));
    let start = session.created;
    let stats = |ms, loss, rtt_ms| Event::PeerStats(str0m::stats::PeerStats {
        peer_bytes_rx: 0,
        peer_bytes_tx: 0,
        bytes_rx: 0,
        bytes_tx: 0,
        timestamp: start + Duration::from_millis(ms),
        bwe_tx: Some(Bitrate::kbps(12_000)),
        egress_loss_fraction: loss,
        ingress_loss_fraction: None,
        rtt: Some(Duration::from_millis(rtt_ms)),
        selected_candidate_pair: None,
    });

    // Outage 1: feedback resumes at 3_100 ms, and another viewer's request
    // already delivered a fresh keyframe to this viewer at 3_150 ms before this
    // viewer's PeerStats fires at 3_200 ms -> no duplicate request.
    session.received_input(start + Duration::from_millis(3_000));
    session.received_input(start + Duration::from_millis(3_100));
    session.outgoing.get_mut(&21).unwrap().last_keyframe_sent_at =
        Some(start + Duration::from_millis(3_150));
    session.event(stats(3_200, Some(0.12), 8));
    assert!(
        requests.try_recv().is_err(),
        "post-outage keyframe already sent to this viewer must prevent a duplicate request"
    );

    // Outage 2 (after 2 s quiet): last keyframe was sent BEFORE feedback resumed
    // (at 6_049 ms inside the 6_000..6_100 ms outage) -> repair MUST still fire.
    session.received_input(start + Duration::from_millis(6_000));
    session.outgoing.get_mut(&21).unwrap().last_keyframe_sent_at =
        Some(start + Duration::from_millis(6_049));
    session.received_input(start + Duration::from_millis(6_100));
    session.event(stats(6_160, Some(0.12), 8));
    assert_eq!(requests.try_recv(), Ok(21));
}

#[test]
fn tx_packet_classifier_separates_primary_rtx_padding_probe_and_rtcp() {
    let make_rtp = |v_p: u8, m_pt: u8, ssrc: u32, len: usize| {
        let mut pkt = vec![0u8; len];
        pkt[0] = v_p;
        pkt[1] = m_pt;
        pkt[8..12].copy_from_slice(&ssrc.to_be_bytes());
        pkt
    };
    let pri = make_rtp(0x80, 0x80 | 96, 1111, 1200);
    let rtx = make_rtp(0x80, 97, 2222, 1202);
    let rtx_pad = make_rtp(0xa0, 97, 2222, 240);
    let probe = make_rtp(0xa0, 96, 0, 240);
    let other_rtp = make_rtp(0x80, 111, 3333, 120);
    let rtcp = [0x80, 200, 0, 6, 0, 0, 4, 87, 0, 0, 0, 0];
    let stun = [0x00, 0x01, 0x00, 0x00, 0x21, 0x12, 0xa4, 0x42];

    assert_eq!(
        classify_tx_packet(&pri, Some(1111), 96, Some(2222)),
        TxPacketKind::PrimaryMedia
    );
    assert_eq!(
        classify_tx_packet(&rtx, Some(1111), 96, Some(2222)),
        TxPacketKind::RtxResend
    );
    assert_eq!(
        classify_tx_packet(&rtx_pad, Some(1111), 96, Some(2222)),
        TxPacketKind::RtxPadding
    );
    assert_eq!(
        classify_tx_packet(&probe, Some(1111), 96, Some(2222)),
        TxPacketKind::ProbePadding
    );
    assert_eq!(
        classify_tx_packet(&other_rtp, Some(1111), 96, Some(2222)),
        TxPacketKind::OtherRtp
    );
    assert_eq!(
        classify_tx_packet(&rtcp, Some(1111), 96, Some(2222)),
        TxPacketKind::Rtcp
    );
    assert_eq!(
        classify_tx_packet(&stun, Some(1111), 96, Some(2222)),
        TxPacketKind::NonRtp
    );

    let mut counters = TxDiagCounters::default();
    counters.record_tx(TxPacketKind::PrimaryMedia, 1200);
    counters.record_tx(TxPacketKind::RtxResend, 1202);
    counters.record_tx(TxPacketKind::RtxPadding, 240);
    counters.record_tx(TxPacketKind::ProbePadding, 240);
    counters.record_tx(TxPacketKind::Rtcp, 48);
    let snap = counters.take_interval();
    assert_eq!((snap.pri_pkts, snap.pri_bytes), (1, 1200));
    assert_eq!((snap.rtx_pkts, snap.rtx_bytes), (1, 1202));
    assert_eq!((snap.pad_pkts, snap.pad_bytes), (1, 240));
    assert_eq!((snap.probe_pkts, snap.probe_bytes), (1, 240));
    assert_eq!(snap.rtcp_bytes, 48);
    assert_eq!(counters, TxDiagCounters::default());
}

#[test]
fn two_viewer_policy_adapts_after_transient_hold_protects_extreme_and_recovers() {
    let mut bwe = TrackBwe::default();
    let t0 = Instant::now();
    // Native 12 Mbps stream watched by two browser peers (dayRttOne shape).
    bwe.note_relayed_grant((1, 21), 12_000, t0);
    bwe.update_viewer_at(1, &[21], 10, 18_800, t0);
    bwe.update_viewer_at(1, &[21], 11, 18_600, t0);
    assert_eq!(bwe.fresh_for((1, 21), t0), Some(18_600));

    // Brief transient dip on viewer 10 rebounds before PAIR_TRANSIENT_HOLD:
    // healthy viewer 11 is never pulled down.
    bwe.update_viewer_at(1, &[21], 10, 4_500, t0 + Duration::from_millis(50));
    assert_eq!(
        bwe.fresh_for((1, 21), t0 + Duration::from_millis(50) + PAIR_TRANSIENT_HOLD - Duration::from_millis(1)),
        Some(18_600)
    );
    bwe.update_viewer_at(1, &[21], 10, 16_000, t0 + Duration::from_millis(140));
    assert_eq!(bwe.fresh_for((1, 21), t0 + Duration::from_millis(400)), Some(16_000));

    // Sustained 6 Mbps cap on viewer 10: a follow-up lower reading does not
    // reset the hold timer, so the pair adapts right at PAIR_TRANSIENT_HOLD.
    let drop_at = t0 + Duration::from_millis(500);
    bwe.update_viewer_at(1, &[21], 10, 4_800, drop_at);
    bwe.update_viewer_at(1, &[21], 10, 4_400, drop_at + Duration::from_millis(60));
    assert_eq!(
        bwe.fresh_for((1, 21), drop_at + PAIR_TRANSIENT_HOLD - Duration::from_millis(1)),
        Some(18_600)
    );
    assert_eq!(
        bwe.fresh_for((1, 21), drop_at + PAIR_TRANSIENT_HOLD),
        Some(4_400)
    );

    // Extreme collapsed link (< 20% of 12_000 grant = 2_400) is ignored so it
    // does not destroy the healthy peer's stream.
    let extreme_at = drop_at + Duration::from_millis(400);
    bwe.update_viewer_at(1, &[21], 10, 1_800, extreme_at);
    assert_eq!(
        bwe.fresh_for((1, 21), extreme_at + PAIR_TRANSIENT_HOLD * 3),
        Some(18_600)
    );

    // If both viewers are genuinely low (within 50% of each other), adapt even
    // below the asymmetric extreme floor.
    bwe.update_viewer_at(1, &[21], 11, 2_000, extreme_at + Duration::from_millis(500));
    assert_eq!(
        bwe.fresh_for((1, 21), extreme_at + Duration::from_millis(500)),
        Some(1_800)
    );

    // Restore healthy peer and sustained 4_400 capped peer, then verify:
    // 1. Adding a 3rd healthy viewer immediately restores 3+ outlier isolation.
    let t_tri = extreme_at + Duration::from_millis(800);
    bwe.update_viewer_at(1, &[21], 11, 18_600, t_tri);
    bwe.update_viewer_at(1, &[21], 10, 4_400, t_tri);
    assert_eq!(
        bwe.fresh_for((1, 21), t_tri + PAIR_TRANSIENT_HOLD),
        Some(4_400)
    );
    let t_join = t_tri + Duration::from_millis(300);
    bwe.update_viewer_at(1, &[21], 12, 18_400, t_join);
    assert_eq!(bwe.fresh_for((1, 21), t_join), Some(18_400));
    assert_eq!(
        bwe.fresh_for((1, 21), t_join + PAIR_TRANSIENT_HOLD * 3),
        Some(18_400)
    );
    // 2. When 2 of 3 are slow, 3+ majority handling still adapts down.
    bwe.update_viewer_at(1, &[21], 12, 4_900, t_join + Duration::from_millis(50));
    assert_eq!(
        bwe.fresh_for((1, 21), t_join + Duration::from_millis(50)),
        Some(4_400)
    );
    // 3. Back to two viewers and full recovery when the capped link lifts.
    bwe.remove_viewer_at(1, &[21], 12, t_join + Duration::from_millis(100));
    let t_lift = t_join + Duration::from_millis(400);
    bwe.update_viewer_at(1, &[21], 10, 15_500, t_lift);
    assert_eq!(bwe.fresh_for((1, 21), t_lift), Some(15_500));
    bwe.update_viewer_at(1, &[21], 10, 18_900, t_lift + Duration::from_millis(50));
    assert_eq!(
        bwe.fresh_for((1, 21), t_lift + Duration::from_millis(50)),
        Some(18_600)
    );
}

#[test]
fn shed_recovery_cooldown_starts_on_dispatch_only() {
    let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    let mut viewer = Session::new(1, 2, permit, None, &[], "", None, None);
    viewer.outgoing.insert(21, video_outgoing(Mid::from("a")));
    let (control, mut requests) = mpsc::channel(1);
    viewer.watch_control = Some(control);
    let now = Instant::now();
    viewer.want_keyframe(21, now, WatchRepair::Browser);
    viewer.outgoing.get_mut(&21).unwrap().shedding = true;
    let attempt = |viewer: &mut Session, at| {
        if viewer.outgoing[&21].recovery_due(at) {
            viewer.want_keyframe(21, at, WatchRepair::Shed);
        }
    };
    // The leg drained while the browser request was still coalescing.
    attempt(&mut viewer, now + Duration::from_millis(80));
    assert_eq!(viewer.outgoing[&21].last_shed_keyframe, None);
    assert_eq!(viewer.watch_kf_requests, 1);
    // The browser request still occupies the control queue after coalescing.
    attempt(&mut viewer, now + KEYFRAME_COALESCE);
    assert_eq!(viewer.outgoing[&21].last_shed_keyframe, None);
    assert_eq!(requests.try_recv(), Ok(21));
    let sent = now + KEYFRAME_COALESCE + HOUSEKEEPING;
    attempt(&mut viewer, sent);
    assert_eq!(requests.try_recv(), Ok(21));
    assert_eq!(viewer.outgoing[&21].last_shed_keyframe, Some(sent));
    attempt(&mut viewer, sent + SHED_KEYFRAME_INTERVAL - HOUSEKEEPING);
    assert!(requests.try_recv().is_err());
    attempt(&mut viewer, sent + SHED_KEYFRAME_INTERVAL);
    assert_eq!(requests.try_recv(), Ok(21));
    assert_eq!(viewer.watch_kf_requests, 3);
}

#[test]
fn full_repair_channel_keeps_the_next_request_eligible() {
    let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    let mut viewer = Session::new(1, 2, permit, None, &[], "", None, None);
    viewer.outgoing.insert(21, video_outgoing(Mid::from("a")));
    let (control, mut requests) = mpsc::channel(1);
    control.try_send(22).unwrap();
    viewer.watch_control = Some(control);
    let now = Instant::now();
    viewer.want_keyframe(21, now, WatchRepair::Burst);
    assert_eq!(viewer.watch_kf_requests, 0);
    assert_eq!(requests.try_recv(), Ok(22));
    viewer.want_keyframe(21, now, WatchRepair::Burst);
    assert_eq!(requests.try_recv(), Ok(21));
    assert_eq!(viewer.watch_kf_requests, 1);
}

#[test]
fn burst_loss_deduplicates_peer_and_post_repair_short_gaps_without_suppressing_new_outages() {
    let shared: Arc<Mutex<TrackBwe>> = Arc::default();
    let make_viewer = |id: u64, created: Instant| {
        let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
        let mut session = Session::new(id, 2, permit, None, &[], "", None, None);
        session.created = created;
        session.last_input = created;
        session.bwe_enabled = true;
        session.track_bwe = Some(shared.clone());
        session.watched_video_tracks.push(21);
        session.outgoing.insert(21, video_outgoing(Mid::from("a")));
        let (control, requests) = mpsc::channel(10);
        session.watch_control = Some(control);
        (session, requests)
    };
    let start = Instant::now();
    let (mut a, mut req_a) = make_viewer(1, start);
    let (mut b, mut req_b) = make_viewer(2, start);
    let (mut c, mut req_c) = make_viewer(3, start);
    let stats = |ms, loss, rtt_ms| {
        Event::PeerStats(str0m::stats::PeerStats {
            peer_bytes_rx: 0,
            peer_bytes_tx: 0,
            bytes_rx: 0,
            bytes_tx: 0,
            timestamp: start + Duration::from_millis(ms),
            bwe_tx: Some(Bitrate::kbps(12_000)),
            egress_loss_fraction: loss,
            ingress_loss_fraction: None,
            rtt: Some(Duration::from_millis(rtt_ms)),
            selected_candidate_pair: None,
        })
    };

    let feed_clean = |s: &mut Session, from_ms: u64, to_ms: u64| {
        for ms in (from_ms..=to_ms).step_by(40) {
            s.received_input(start + Duration::from_millis(ms));
        }
    };

    // 1. Simultaneous outage on A and B: A requests at 3_158 ms; B (short-gap
    // only, no recent >=85 ms gap) fires at 3_160 ms before A's keyframe
    // reaches B -> deduplicated via shared TrackBwe.
    feed_clean(&mut a, 2_600, 3_000);
    feed_clean(&mut b, 2_600, 3_000);
    feed_clean(&mut c, 2_600, 3_000);
    a.received_input(start + Duration::from_millis(3_117));
    b.received_input(start + Duration::from_millis(3_032));
    b.received_input(start + Duration::from_millis(3_116));
    a.event(stats(3_158, Some(0.12), 8));
    assert_eq!(req_a.try_recv(), Ok(21));
    b.event(stats(3_160, Some(0.12), 8));
    assert!(
        req_b.try_recv().is_err(),
        "in-flight peer burst repair must suppress duplicate request for the same outage"
    );

    // 2. Post-repair normal 60-84 ms RTCP spacing must NOT defeat already_repaired
    // on either a long-gap viewer (B) or a short-gap-only viewer (C).
    feed_clean(&mut a, 5_600, 6_000);
    feed_clean(&mut b, 5_600, 6_000);
    feed_clean(&mut c, 5_600, 6_000);
    a.received_input(start + Duration::from_millis(6_117));
    b.received_input(start + Duration::from_millis(6_117));
    c.received_input(start + Duration::from_millis(6_032));
    c.received_input(start + Duration::from_millis(6_116));
    a.event(stats(6_158, Some(0.12), 8));
    assert_eq!(req_a.try_recv(), Ok(21));
    // Repair keyframe arrives at B and C at 6_160 ms.
    let kf_at = start + Duration::from_millis(6_160);
    for s in [&mut b, &mut c] {
        let out = s.outgoing.get_mut(&21).unwrap();
        out.last_keyframe_sent_at = Some(kf_at);
        out.burst_repaired_at = Some(kf_at);
    }
    // Normal 65 ms RTCP spacing lands AFTER the repair keyframe on both B and C.
    b.received_input(start + Duration::from_millis(6_182));
    c.received_input(start + Duration::from_millis(6_162));
    c.received_input(start + Duration::from_millis(6_227));
    b.event(stats(6_200, Some(0.12), 8));
    c.event(stats(6_230, Some(0.12), 8));
    assert!(
        req_b.try_recv().is_err(),
        "normal short RTCP spacing must not mask an already-repaired >=85 ms outage"
    );
    assert!(
        req_c.try_recv().is_err(),
        "normal short RTCP spacing right after a burst-repair keyframe must not duplicate repair"
    );

    // 3. Valid NEW independent outage on B (>=85 ms) and C (split 65 ms ending
    // >=100 ms after the previous repair keyframe) MUST still fire.
    a.received_input(start + Duration::from_millis(9_003));
    a.received_input(start + Duration::from_millis(9_117));
    a.event(stats(9_158, Some(0.12), 8));
    assert_eq!(req_a.try_recv(), Ok(21));
    let kf2 = start + Duration::from_millis(9_160);
    for s in [&mut b, &mut c] {
        let out = s.outgoing.get_mut(&21).unwrap();
        out.last_keyframe_sent_at = Some(kf2);
        out.burst_repaired_at = Some(kf2);
    }
    // Independent 100 ms blackout on B at 9_170..9_270 ms.
    b.received_input(start + Duration::from_millis(9_170));
    b.received_input(start + Duration::from_millis(9_270));
    b.event(stats(9_310, Some(0.12), 8));
    assert_eq!(
        req_b.try_recv(),
        Ok(21),
        "independent >=85 ms outage after a peer repair must still request a keyframe"
    );
    // B's request already covers a gap ending at 9_270. Deliver its repair
    // and model a *later* split gap on C. Keep feedback flowing first so
    // the long gap before this phase cannot satisfy the short-gap test.
    let kf3 = start + Duration::from_millis(9_312);
    let out = c.outgoing.get_mut(&21).unwrap();
    out.last_keyframe_sent_at = Some(kf3);
    out.burst_repaired_at = Some(kf3);
    for ms in (9_000..=9_360).step_by(40) {
        c.received_input(start + Duration::from_millis(ms));
    }
    c.received_input(start + Duration::from_millis(9_425));
    c.event(stats(9_450, Some(0.12), 8));
    assert_eq!(
        req_c.try_recv(),
        Ok(21),
        "independent split outage >=100 ms after a peer repair must still request a keyframe"
    );
}

#[test]
fn shedding_clears_stale_rtx_cache_on_entry_and_recovery_only() {
    let config = str0m::RtcConfig::new()
        .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
        .clear_codecs()
        .enable_vp8(true);
    let mut browser = config.build(Instant::now());
    let addr = "127.0.0.1:9002".parse().unwrap();
    browser.add_local_candidate(Candidate::host(addr, "udp").unwrap());
    let mut api = browser.sdp_api();
    let watch_mid = api.add_media(MediaKind::Video, Flow::RecvOnly, None, None, None);
    let (offer, _) = api.apply().unwrap();
    let tracks = [TrackMap {
        mid: watch_mid.to_string(),
        track: 21,
        generation: None,
        direction: Direction::Watch,
        kind: Kind::Video,
        codec: Some(Codec::Vp8),
        audio_source: None,
    }];
    let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    let mut session = Session::new(
        1,
        2,
        permit,
        None,
        &tracks,
        &offer.to_sdp_string(),
        None,
        Some(12_000),
    );
    session.negotiate(addr, offer, &tracks, None).unwrap();
    session.connected = true;
    let (control, _requests) = mpsc::channel(4);
    session.watch_control = Some(control);
    let t0 = Instant::now();
    let frame = |seq: u8, rtp_time: u32, keyframe: bool| DecodedMedia {
        track: 21,
        kind: Kind::Video,
        codec: Codec::Vp8,
        keyframe,
        sequence: seq,
        rtp_time,
        payload: Arc::from(&[0u8; 64][..]),
    };

    // Healthy keyframe + delta with no congestion: RTX cache is untouched.
    session.send(frame(0, 90_000, true), None, t0);
    session.send(frame(1, 91_500, false), None, t0 + Duration::from_millis(16));
    assert_eq!(session.shed_events, 0);
    assert_eq!(session.rtx_cache_resets, 0);

    // Sustained loss + >=50 ms non-keyframe backlog enters shedding and clears
    // stale pre-shed RTX cache once (never on every dropped delta).
    session.event(Event::PeerStats(str0m::stats::PeerStats {
        peer_bytes_rx: 0,
        peer_bytes_tx: 0,
        bytes_rx: 0,
        bytes_tx: 0,
        timestamp: t0 + Duration::from_millis(50),
        bwe_tx: Some(Bitrate::kbps(5_000)),
        egress_loss_fraction: Some(0.15),
        ingress_loss_fraction: None,
        rtt: Some(Duration::from_millis(55)),
        selected_candidate_pair: None,
    }));
    session.outgoing.get_mut(&21).unwrap().inflight.clear();
    session
        .outgoing
        .get_mut(&21)
        .unwrap()
        .inflight
        .push_back(InflightFrame {
            enqueued_at: t0 + Duration::from_millis(16),
            rtp_time: 91_500,
            keyframe: false,
            bytes: 1_200,
        });
    session.send(frame(2, 93_000, false), None, t0 + Duration::from_millis(80));
    assert!(session.outgoing[&21].shedding);
    assert_eq!(session.shed_events, 1);
    assert_eq!(session.rtx_cache_resets, 1);
    session.send(frame(3, 94_500, false), None, t0 + Duration::from_millis(96));
    assert_eq!(session.shed_frames, 2);
    assert_eq!(session.rtx_cache_resets, 1);

    // Once the media queue drains, the shed-ending recovery keyframe clears any
    // residual pre-shed RTX cache before writing; later healthy keyframes keep RTX.
    session.outgoing.get_mut(&21).unwrap().inflight.clear();
    session.send(frame(4, 96_000, true), None, t0 + Duration::from_millis(120));
    assert!(!session.outgoing[&21].shedding);
    assert_eq!(session.rtx_cache_resets, 2);
    session.outgoing.get_mut(&21).unwrap().inflight.clear();
    session.send(frame(5, 97_500, true), None, t0 + Duration::from_millis(150));
    assert_eq!(session.rtx_cache_resets, 2);
}

/// A negotiated single-track VP8 watch leg, as far as `Session::send` needs.
fn negotiated_video_watch() -> (Session, mpsc::Receiver<u8>, Instant) {
    negotiated_watch_for(Codec::Vp8)
}

fn negotiated_watch_for(codec: Codec) -> (Session, mpsc::Receiver<u8>, Instant) {
    let config = str0m::RtcConfig::new()
        .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
        .clear_codecs()
        .enable_vp8(codec == Codec::Vp8)
        .enable_h265(codec == Codec::H265);
    let mut browser = config.build(Instant::now());
    let addr = "127.0.0.1:9003".parse().unwrap();
    browser.add_local_candidate(Candidate::host(addr, "udp").unwrap());
    let mut api = browser.sdp_api();
    let watch_mid = api.add_media(MediaKind::Video, Flow::RecvOnly, None, None, None);
    let (offer, _) = api.apply().unwrap();
    let tracks = [TrackMap {
        mid: watch_mid.to_string(),
        track: 21,
        generation: None,
        direction: Direction::Watch,
        kind: Kind::Video,
        codec: Some(codec),
        audio_source: None,
    }];
    let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    let mut session = Session::new(
        1,
        2,
        permit,
        None,
        &tracks,
        &offer.to_sdp_string(),
        None,
        Some(12_000),
    );
    session.negotiate(addr, offer, &tracks, None).unwrap();
    session.connected = true;
    let (control, requests) = mpsc::channel(4);
    session.watch_control = Some(control);
    let t0 = Instant::now();
    // Keep the measured media rate under the test's control on a slow host.
    session.incoming_rate_window_start = t0 + Duration::from_secs(3_600);
    (session, requests, t0)
}

fn watch_frame(seq: u8, rtp_time: u32, keyframe: bool) -> DecodedMedia {
    DecodedMedia {
        track: 21,
        kind: Kind::Video,
        codec: Codec::Vp8,
        keyframe,
        sequence: seq,
        rtp_time,
        payload: Arc::from(&[0u8; 64][..]),
    }
}

#[test]
fn native_pressure_drains_once_and_accepts_an_early_independent_picture() {
    for early in [false, true] {
        let (mut s, mut requests, t0) = negotiated_video_watch();
        let now = t0 + Duration::from_secs(3);
        s.event(Event::EgressBitrateEstimate(BweKind::Twcc {
            estimate: Bitrate::kbps(24_000),
            can_probe: true,
        }));
        let mut b = TrackBwe::default();
        b.note_relayed_grant((2, 21), 12_000, now);
        b.update_viewer_at(2, &[21], s.id, 24_000, now);
        b.native_hint((2, 21), now);
        s.track_bwe = Some(Arc::new(Mutex::new(b)));
        s.incoming_rate_kbps = Some(12_000);
        s.incoming_rate_window_start = now - Duration::from_millis(300);
        s.last_input = now - Duration::from_millis(50);
        let Event::PeerStats(mut good) = watch_loss(s.last_input, 0.0) else { unreachable!() };
        good.rtt = Some(Duration::from_millis(5));
        s.event(Event::PeerStats(good));
        s.send(watch_frame(0, 90_000, true), None, s.last_input);
        s.received_input(now);
        s.event(watch_loss(now, 0.12));
        s.send(watch_frame(1, 91_500, false), None, now);
        assert!(s.outgoing[&21].shedding);
        assert_eq!(s.rtx_cache_resets, 1);
        assert!(requests.try_recv().is_err());
        s.outgoing.get_mut(&21).unwrap().inflight.clear();
        if early {
            s.send(watch_frame(2, 93_000, true), None, now + Duration::from_millis(50));
            s.send(watch_frame(3, 94_500, false), None, now + Duration::from_millis(67));
            assert!(!s.outgoing[&21].shedding);
            assert!(requests.try_recv().is_err());
        } else {
            s.send(watch_frame(2, 93_000, false), None, now + Duration::from_millis(130));
            assert_eq!(requests.try_recv(), Ok(21));
            assert_eq!(s.rtx_cache_resets, 1);
        }
    }
}

fn watch_loss(at: Instant, loss: f32) -> Event {
    Event::PeerStats(str0m::stats::PeerStats {
        peer_bytes_rx: 0,
        peer_bytes_tx: 0,
        bytes_rx: 0,
        bytes_tx: 0,
        timestamp: at,
        bwe_tx: Some(Bitrate::kbps(12_000)),
        egress_loss_fraction: Some(loss),
        ingress_loss_fraction: None,
        rtt: Some(Duration::from_millis(55)),
        selected_candidate_pair: None,
    })
}

#[tokio::test]
async fn hevc_retries_a_single_deferred_browser_request_until_a_reference_is_written() {
    let (mut s, mut requests, t0) = negotiated_watch_for(Codec::H265);
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let config = RtcConfig::new(addr, addr);
    let pump = |s: &mut Session, mut now| {
        s.next = now + Duration::from_secs(1);
        assert!(s.pump(&socket, &config, &Mutex::new(TrackBwe::default()), &mut now, true));
    };
    let reference = |seq| DecodedMedia {
        codec: Codec::H265,
        payload: Arc::from(&[0, 0, 0, 1, 0x26, 1, 0x80][..]),
        ..watch_frame(seq, 90_000 + u32::from(seq) * 90_000, true)
    };
    s.want_keyframe(21, t0, WatchRepair::Connected);
    assert_eq!(requests.try_recv(), Ok(21));
    s.send(reference(0), None, t0);
    assert!(s.outgoing[&21].order.started);
    s.want_keyframe(21, t0 + Duration::from_millis(50), WatchRepair::Browser);
    pump(&mut s, t0 + KEYFRAME_RETRY / 2);
    assert!(requests.try_recv().is_err());
    for i in [1, 2] {
        pump(&mut s, t0 + KEYFRAME_RETRY * i);
        assert_eq!(requests.try_recv(), Ok(21));
    }
    s.send(reference(1), None, t0 + Duration::from_secs(1));
    pump(&mut s, t0 + Duration::from_secs(2));
    assert!(requests.try_recv().is_err());
}

#[test]
fn hevc_repairs_a_confirmed_blackout_even_during_startup() {
    let (mut s, mut requests, t0) = negotiated_watch_for(Codec::H265);
    s.outgoing.get_mut(&21).unwrap().last_keyframe_sent_at = Some(t0);
    s.received_input(t0);
    s.event(watch_loss(t0 + Duration::from_millis(100), 0.12));
    assert!(requests.try_recv().is_err());
    s.received_input(t0 + Duration::from_millis(140));
    s.event(watch_loss(t0 + Duration::from_millis(150), 0.12));
    assert_eq!(requests.try_recv(), Ok(21));
    s.event(watch_loss(t0 + Duration::from_millis(320), 0.12));
    assert!(requests.try_recv().is_err());
}

#[test]
fn shedding_leg_takes_a_keyframe_behind_a_short_backlog_only() {
    let t0 = Instant::now();
    let rate_kbps = 6_000;
    let stale = |bytes| InflightFrame {
        enqueued_at: t0,
        rtp_time: 1_000,
        keyframe: false,
        bytes,
    };
    let mut out = video_outgoing(Mid::from("a"));
    let now = t0 + Duration::from_millis(100);

    // 60 KB at 6 Mbps leaves in 80 ms; 200 KB needs 266 ms.
    out.inflight.push_back(stale(60_000));
    assert_eq!(out.backlog_drain(rate_kbps), Duration::from_millis(80));
    assert_eq!(out.admit_late_keyframe(now, rate_kbps), None, "not shedding");
    assert_eq!(out.inflight.len(), 1);

    out.shedding = true;
    out.inflight.push_back(stale(140_000));
    assert_eq!(out.admit_late_keyframe(now, rate_kbps), None, "backlog too long");
    assert_eq!(out.inflight.len(), 2, "a refused keyframe leaves the drain gate intact");
    assert!(out.shed(now, Duration::from_millis(100), true, false));

    out.inflight.pop_back();
    let base = out.admit_late_keyframe(now, rate_kbps);
    assert_eq!(base, Some(now + Duration::from_millis(80)));
    assert_eq!(out.inflight.len(), 1, "a proposal must not forget the queue before the write");
    assert!(!out.recovery_due(now));
    out.inflight.clear();
    assert_eq!(out.admit_late_keyframe(now, rate_kbps), None, "nothing left to wait behind");

    // The writer accepted it. Deltas behind it measure delay from the end of
    // the stale backlog plus the keyframe's own drain allowance (150 ms
    // minimum), so the frames already ahead cannot trip a second shed.
    out.shedding = false;
    out.order.started = true;
    out.inflight.push_back(InflightFrame {
        enqueued_at: base.unwrap(),
        rtp_time: 4_000,
        keyframe: true,
        bytes: 30_000,
    });
    out.inflight.push_back(InflightFrame {
        enqueued_at: now + Duration::from_millis(16),
        rtp_time: 5_500,
        keyframe: false,
        bytes: 12_000,
    });
    let later = now + Duration::from_millis(220);
    assert_eq!(out.non_keyframe_queue_delay(later, rate_kbps), Duration::ZERO);
    assert!(!out.shed(later, out.non_keyframe_queue_delay(later, rate_kbps), false, true));
    // Stale packets still leaving the pacer do not pop the new keyframe.
    out.on_rtp_transmitted(1_000, true, later, rate_kbps);
    assert_eq!(out.inflight.len(), 2);
    // A link that stays stalled still sheds once the allowance is spent.
    let stalled = now + Duration::from_millis(80 + 150 + 60);
    assert!(out.shed(stalled, out.non_keyframe_queue_delay(stalled, rate_kbps), false, true));
    assert_eq!(out.admit_late_keyframe(stalled, rate_kbps), None, "one pending keyframe is enough");
    assert_eq!(out.inflight.len(), 2);
}

#[test]
fn repair_on_the_first_overdue_frame_obeys_the_same_backlog_budget() {
    for (bytes, pending_key, allowed) in [
        (60_000, false, true),
        (60_000, true, false),
        (400_000, false, false),
    ] {
        let (mut session, mut requests, t0) = negotiated_video_watch();
        let at = |ms| t0 + Duration::from_millis(ms);
        session.send(watch_frame(0, 90_000, true), None, t0);
        session.send(watch_frame(1, 91_500, false), None, at(16));
        session.event(watch_loss(at(50), 0.15));
        let out = session.outgoing.get_mut(&21).unwrap();
        out.inflight.clear();
        out.inflight.push_back(InflightFrame {
            enqueued_at: at(16),
            rtp_time: 91_500,
            keyframe: false,
            bytes,
        });
        if pending_key {
            out.inflight.push_back(InflightFrame {
                enqueued_at: at(32),
                rtp_time: 92_000,
                keyframe: true,
                bytes: 1_000,
            });
        }
        // A fresh key arrives exactly when delay first crosses 50 ms.
        session.send(watch_frame(2, 93_000, true), None, at(66));
        let out = &session.outgoing[&21];
        assert_eq!(out.shedding, !allowed);
        assert_eq!(session.shed_frames, u64::from(!allowed));
        assert_eq!(out.inflight.back().unwrap().rtp_time == 93_000, allowed);
        assert!(requests.try_recv().is_err());
    }
}

#[test]
fn repaired_viewer_does_not_shed_every_gop_after_loss_clears() {
    for (loss, rate, age, expect_shed) in [
        (0.0, 3_900, 90, false),
        (0.0046, 3_900, 90, false),
        (0.0046, 2_000, 90, true),
        (0.0046, 3_900, 125, true),
        (0.02, 3_900, 90, true),
        (0.0, 3_900, 125, true),
        (0.0, 2_000, 90, true),
        (0.1, 3_900, 90, true),
    ] {
        let (mut viewer, _requests, t0) = negotiated_video_watch();
        viewer.send(watch_frame(0, 90_000, true), None, t0);
        viewer.send(watch_frame(1, 91_500, false), None, t0 + Duration::from_millis(16));
        viewer.event(watch_loss(t0 + Duration::from_millis(50), loss));
        viewer.last_bwe_raw_kbps = Some(rate);
        viewer.incoming_rate_kbps = Some(2_900);
        let out = viewer.outgoing.get_mut(&21).unwrap();
        out.last_shed_keyframe = Some(t0);
        out.inflight.clear();
        out.inflight.push_back(InflightFrame {
            enqueued_at: t0 + Duration::from_millis(16),
            rtp_time: 91_500,
            keyframe: false,
            bytes: 8_000,
        });
        viewer.send(watch_frame(2, 93_000, false), None, t0 + Duration::from_millis(16 + age));
        assert_eq!(viewer.outgoing[&21].shedding, expect_shed);
    }
}

#[test]
fn keyframe_arriving_just_after_shed_onset_ends_the_stall_without_a_new_request() {
    let (mut session, mut requests, t0) = negotiated_video_watch();
    let at = |ms| t0 + Duration::from_millis(ms);
    let queue = |session: &mut Session, enqueued_at, bytes| {
        let out = session.outgoing.get_mut(&21).unwrap();
        out.inflight.clear();
        out.inflight.push_back(InflightFrame {
            enqueued_at,
            rtp_time: 91_500,
            keyframe: false,
            bytes,
        });
    };
    session.send(watch_frame(0, 90_000, true), None, t0);
    session.send(watch_frame(1, 91_500, false), None, at(16));
    session.event(watch_loss(at(50), 0.15));

    // Loss with a 64 ms backlog starts shedding.
    queue(&mut session, at(16), 1_200);
    session.send(watch_frame(2, 93_000, false), None, at(80));
    assert!(session.outgoing[&21].shedding);
    assert_eq!((session.shed_events, session.shed_frames), (1, 1));

    // Another viewer's keyframe lands 16 ms later with one small frame still
    // queued. Refusing it used to cost a full publisher keyframe interval.
    session.send(watch_frame(3, 94_500, true), None, at(96));
    let out = &session.outgoing[&21];
    assert!(!out.shedding);
    assert_eq!(session.shed_frames, 1);
    assert_eq!(out.inflight.len(), 1);
    assert!(out.inflight[0].keyframe);
    assert_eq!(out.last_shed_keyframe, None);
    assert!(requests.try_recv().is_err(), "the delivered keyframe needs no request");
    session.send(watch_frame(4, 96_000, false), None, at(112));
    assert_eq!(session.shed_frames, 1, "the chain continues behind the keyframe");

    // A long backlog keeps the original rule: wait for the drain, then ask.
    // 400 KB at the leg's 15 Mbps starting pace needs 213 ms.
    session.event(watch_loss(at(150), 0.15));
    queue(&mut session, at(112), 400_000);
    session.send(watch_frame(5, 97_500, false), None, at(180));
    assert!(session.outgoing[&21].shedding);
    session.send(watch_frame(6, 99_000, true), None, at(196));
    assert!(session.outgoing[&21].shedding, "a keyframe must not join a long backlog");
    assert_eq!(session.outgoing[&21].inflight.len(), 1);
    assert!(requests.try_recv().is_err());
    session.outgoing.get_mut(&21).unwrap().inflight.clear();
    session.send(watch_frame(7, 100_500, false), None, at(212));
    assert_eq!(requests.try_recv(), Ok(21));
}

#[test]
fn owner_queue_peak_survives_drain_and_resets_per_interval() {
    let (mut session, _requests, t0) = negotiated_video_watch();
    let at = |ms| t0 + Duration::from_millis(ms);
    session.send(watch_frame(0, 90_000, true), None, t0);
    session.send(watch_frame(1, 91_500, false), None, at(16));
    let out = session.outgoing.get_mut(&21).unwrap();
    out.inflight.clear();
    out.inflight.push_back(InflightFrame {
        enqueued_at: at(16),
        rtp_time: 91_500,
        keyframe: false,
        bytes: 25_000,
    });
    session.send(watch_frame(2, 93_000, false), None, at(160));
    let out = session.outgoing.get_mut(&21).unwrap();
    out.inflight.clear();
    out.sample.discarded = 7;
    let drained = out.take_queue_sample(at(1_000), 12_000);
    assert_eq!((drained.queue_ms, drained.peak_queue_ms), (0, 144));
    let clear = out.take_queue_sample(at(2_000), 12_000);
    assert_eq!((clear.queue_ms, clear.peak_queue_ms, clear.discarded), (0, 0, 7));
}

#[tokio::test]
async fn owner_queue_timer_tracks_aging_without_a_new_frame() {
    static METRICS: std::sync::OnceLock<crate::health::StreamMetrics> = std::sync::OnceLock::new();
    let metrics = METRICS.get_or_init(Default::default);
    let (mut session, _requests, t0) = negotiated_video_watch();
    session.metrics = Some(metrics);
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let config = RtcConfig::new(addr, addr);
    // Keep the pacer idle until the sample and simulate an outstanding
    // delta which no further publisher frame arrives to measure.
    let mut now = t0 + Duration::from_millis(1_100);
    session.next = now + Duration::from_secs(1);
    session.outgoing.get_mut(&21).unwrap().inflight.push_back(InflightFrame {
        enqueued_at: t0 + Duration::from_millis(950),
        rtp_time: 91_500,
        keyframe: false,
        bytes: 25_000,
    });
    assert!(session.pump(&socket, &config, &Mutex::new(TrackBwe::default()), &mut now, true));
    let rows = metrics.recent(10_000);
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].queue_ms, rows[0].peak_queue_ms), (150, 150));
    assert_eq!(metrics.snapshot().max_queue_delay_ms, 150);
    assert_eq!(session.max_queue_delay_ms, 150);
}

#[test]
fn repaired_outage_loss_tail_does_not_shed_while_the_pacer_outruns_the_media() {
    let (mut session, _requests, t0) = negotiated_video_watch();
    let at = |ms| t0 + Duration::from_millis(ms);
    let queue = |session: &mut Session, enqueued_at| {
        let out = session.outgoing.get_mut(&21).unwrap();
        out.inflight.clear();
        out.inflight.push_back(InflightFrame {
            enqueued_at,
            rtp_time: 91_500,
            keyframe: false,
            bytes: 25_000,
        });
    };
    assert!(session.backlog_is_structural(), "unknown rates keep the cautious rule");
    session.send(watch_frame(0, 90_000, true), None, t0);
    session.send(watch_frame(1, 91_500, false), None, at(16));

    // nextDelayBurst, leg 2: 13 % rolling loss left by a 100 ms outage, the
    // estimate still 14.3 Mbps against 12.2 Mbps of media. Resends go first
    // and hold primary media back for 64 ms. That clears by itself.
    session.event(watch_loss(at(50), 0.13));
    session.last_bwe_raw_kbps = Some(14_304);
    session.incoming_rate_kbps = Some(12_200);
    assert!(!session.backlog_is_structural());
    queue(&mut session, at(16));
    session.send(watch_frame(2, 93_000, false), None, at(80));
    assert!(!session.outgoing[&21].shedding);
    assert_eq!(session.shed_events, 0);

    // The normal queue-age limit still applies to that leg.
    queue(&mut session, at(80));
    session.send(watch_frame(3, 94_500, false), None, at(80 + 250));
    assert!(session.outgoing[&21].shedding);
    assert_eq!(session.shed_events, 1);

    // nextOneFinal, leg 4: the estimate fell to 5.7 Mbps under 12 Mbps of
    // media. The backlog can only grow, so loss still shortens the wait.
    let (mut session, _requests, t0) = negotiated_video_watch();
    let at = |ms| t0 + Duration::from_millis(ms);
    session.send(watch_frame(0, 90_000, true), None, t0);
    session.send(watch_frame(1, 91_500, false), None, at(16));
    session.event(watch_loss(at(50), 0.13));
    session.last_bwe_raw_kbps = Some(5_668);
    session.incoming_rate_kbps = Some(12_000);
    assert!(session.backlog_is_structural());
    queue(&mut session, at(16));
    session.send(watch_frame(2, 93_000, false), None, at(80));
    assert!(session.outgoing[&21].shedding);
    assert_eq!(session.shed_events, 1);
}
