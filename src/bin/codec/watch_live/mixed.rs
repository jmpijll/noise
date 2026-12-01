//! Two independently authenticated viewers concurrently watch both PQ sources.
//! Each has its own decoder and output surface per stream. Both viewers exchange
//! checked synthetic Opus through the same voice channel for the entire watch.
use super::*;
use crate::opus_voice;
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Present {
    None,
    Sdr,
    Both,
}

pub(crate) async fn run(
    files: [&Path; 2],
    channel: i64,
    tracks: [u8; 2],
    seconds: u32,
    present: Present,
) -> Result<()> {
    let _timer = crate::pipeline::TimerResolution::acquire()?;
    ensure!(
        (2..=120).contains(&seconds),
        "sample seconds must be in 2..=120"
    );
    ensure!(
        tracks[0] % 2 != tracks[1] % 2 && tracks.iter().all(|t| !opus_voice::TRACKS.contains(t)),
        "choose one track of each synthetic scene, distinct from the two voice tracks"
    );
    let [hdr, sdr] = [Login::load(files[0])?, Login::load(files[1])?];
    #[cfg(feature = "windows-capture")]
    let (pq_sink, [pq_a, pq_b]) = viewer_output(tracks, HdrOutput::Pq, present == Present::Both)?;
    #[cfg(feature = "windows-capture")]
    let (sdr_sink, [sdr_a, sdr_b]) =
        viewer_output(tracks, HdrOutput::Sdr, present != Present::None)?;
    #[cfg(not(feature = "windows-capture"))]
    let [pq_a, pq_b, sdr_a, sdr_b] = {
        ensure!(
            present == Present::None,
            "DXGI presentation requires windows-capture"
        );
        [
            VideoOutput::Hdr(HdrOutput::Pq),
            VideoOutput::Hdr(HdrOutput::Pq),
            VideoOutput::Hdr(HdrOutput::Sdr),
            VideoOutput::Hdr(HdrOutput::Sdr),
        ]
    };
    let call = super::call::Call::open(&hdr, &sdr, channel, opus_voice::TRACKS).await?;
    let requested = Instant::now();
    let results = tokio::try_join!(
        watch(
            (&hdr).into(),
            channel,
            tracks[0],
            seconds,
            requested,
            pq_a,
            None
        ),
        watch(
            (&hdr).into(),
            channel,
            tracks[1],
            seconds,
            requested,
            pq_b,
            None
        ),
        watch(
            (&sdr).into(),
            channel,
            tracks[0],
            seconds,
            requested,
            sdr_a,
            None
        ),
        watch(
            (&sdr).into(),
            channel,
            tracks[1],
            seconds,
            requested,
            sdr_b,
            None
        ),
        call.measure(requested, seconds)
    );
    call.close_gracefully().await;
    let (ah, bh, asdr, bsdr, voice) = results?;
    #[cfg(feature = "windows-capture")]
    let presentations = [pq_sink, sdr_sink]
        .into_iter()
        .flatten()
        .map(|sink| sink.finish())
        .collect::<Result<Vec<_>>>()?;
    #[cfg(not(feature = "windows-capture"))]
    let presentations: [serde_json::Value; 0] = [];
    #[cfg(feature = "windows-capture")]
    let display_timing = presentations
        .iter()
        .flat_map(|r| r.slots.iter().zip([&ah, &bh]))
        .map(|(slot, path)| {
            crate::local_clock::score_presented(
                slot,
                requested,
                requested + std::time::Duration::from_secs(seconds.into()),
                path.pixels.nominal_fps,
            )
        })
        .collect::<Result<Vec<_>>>()?;
    #[cfg(not(feature = "windows-capture"))]
    let display_timing: [serde_json::Value; 0] = [];
    #[cfg(feature = "windows-capture")]
    let display_deadlines = display_timing.iter().all(|s| s.deadline_met == Some(true));
    #[cfg(not(feature = "windows-capture"))]
    let display_deadlines = true;
    #[cfg(feature = "windows-capture")]
    let backbuffers = presentations
        .iter()
        .flat_map(|report| {
            let pq = report.color == noise_relay::native_video::decoder::PresentationColor::Pq2020;
            report
                .slots
                .iter()
                .zip([&ah, &bh])
                .map(move |(slot, track)| {
                    conversion::compare_backbuffer(slot, &track.pixels.color_frames, pq)
                })
        })
        .collect::<Vec<_>>();
    #[cfg(not(feature = "windows-capture"))]
    let backbuffers: [serde_json::Value; 0] = [];
    #[cfg(feature = "windows-capture")]
    let presented = backbuffers.iter().all(|r| r.passed)
        && presentations.iter().all(|r| {
            r.successful_presents >= 2
                && r.failed_presents == 0
                && r.last_error.is_none()
                && r.slots.iter().all(|s| {
                    s.distinct_presented_ids >= 2
                        && s.wrong_track_markers == 0
                        && s.invalid_markers == 0
                })
        });
    #[cfg(not(feature = "windows-capture"))]
    let presented = true;
    let conversions = [
        conversion::compare(
            tracks[0],
            &ah.pixels.color_frames,
            &asdr.pixels.color_frames,
        ),
        conversion::compare(
            tracks[1],
            &bh.pixels.color_frames,
            &bsdr.pixels.color_frames,
        ),
    ];
    let tracks = [ah, bh, asdr, bsdr];
    let verified = tracks.iter().all(|p| {
        p.pixels.observed_ids >= 2
            && p.pixels.invalid_ids == 0
            && p.pixels
                .color_patches
                .as_ref()
                .is_some_and(|c| c.checked_pictures >= 2 && c.mismatched_pictures == 0)
    }) && conversions.iter().all(|c| c.passed);
    let deadlines = tracks.iter().all(|p| {
        p.pixels.max_pixel_gap_us <= 250_000
            && p.pixels
                .same_host
                .same_host_scheduled_to_pixel
                .as_ref()
                .is_some_and(|s| s.deadline_met)
    }) && voice.iter().all(|v| v.deadline_met)
        && display_deadlines;
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "scope":"four authenticated native source-to-GPU-readback paths on one Windows PC, two-way Opus through decoded PCM",
            "sample_seconds":seconds, "hdr_viewer_member_id":call.members[0], "sdr_viewer_member_id":call.members[1],
            "dxgi_presentation":presentations, "backbuffer_color":backbuffers, "dxgi_verified":(!presentations.is_empty()).then_some(presented), "dxgi_timing":display_timing, "tracks":tracks, "opus_voice":voice, "color_and_identity_verified":verified,
            "sdr_conversion_from_decoded_pq":conversions,
            "playback_deadlines_met":deadlines, "physical_outputs_observed":false
        }))?
    );
    ensure!(
        verified && presented,
        "decoded colour patches, source IDs or requested DXGI presentation failed verification"
    );
    Ok(())
}

#[cfg(feature = "windows-capture")]
fn viewer_output(
    tracks: [u8; 2],
    mode: HdrOutput,
    enabled: bool,
) -> Result<(
    Option<noise_relay::native_video::decoder::PresentationSink>,
    [VideoOutput; 2],
)> {
    use noise_relay::native_video::decoder::{
        PresentationColor, PresentationConfig, PresentationSink, Slot,
    };
    if !enabled {
        return Ok((None, [VideoOutput::Hdr(mode), VideoOutput::Hdr(mode)]));
    }
    let mut sink = PresentationSink::open(PresentationConfig {
        color: match mode {
            HdrOutput::Pq => PresentationColor::Pq2020,
            HdrOutput::Sdr => PresentationColor::PqToSdr709,
        },
        tracks,
        expected_scenes: tracks.map(|t| 2 - t % 2),
        ..Default::default()
    })?;
    let a = VideoOutput::HdrPresented(mode, sink.take_tap(Slot::Left)?);
    let b = VideoOutput::HdrPresented(mode, sink.take_tap(Slot::Right)?);
    Ok((Some(sink), [a, b]))
}
