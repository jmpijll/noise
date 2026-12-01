//! Publish a timed AV1 fixture into an ordinary member voice channel.
use std::{io::BufReader, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use noise_relay::{
    client::{
        self,
        publish::{Av1Publisher, VideoColor, VideoFormat},
    },
    frame,
    rtc::media,
};
use tokio::{
    sync::mpsc,
    task::JoinSet,
    time::{Instant, sleep_until},
};

use super::ivf::{IvfFrame, IvfHeader};

pub async fn run(file: &Path, channel: i64, track: u8, input: &Path) -> Result<()> {
    let mut reader = BufReader::new(std::fs::File::open(input)?);
    let header = IvfHeader::read(&mut reader)?;
    let metadata = super::ffmpeg::probe_ivf(input).await?;
    let color = match metadata.color_transfer.as_str() {
        "bt709" | "iec61966-2-1" | "smpte170m" => VideoColor::Sdr,
        "smpte2084" | "arib-std-b67" => VideoColor::Hdr,
        _ => VideoColor::Unspecified,
    };
    let fps = metadata
        .measured_fps
        .unwrap_or_else(|| header.fps_num.div_ceil(header.fps_den).clamp(1, 120));
    let format = VideoFormat {
        width: header.width,
        height: header.height,
        fps: fps.try_into()?,
        color,
    };
    let Av1Publisher {
        endpoint,
        connection: conn,
        ..
    } = Av1Publisher::join(&client::Login::load(file)?, channel, track, format, false).await?;
    let (tx, mut rx) = mpsc::channel(2);
    let reading = tokio::task::spawn_blocking(move || -> Result<()> {
        while let Some(unit) = IvfFrame::read_next(&mut reader, media::MAX_VIDEO_PAYLOAD)? {
            if tx.blocking_send(unit).is_err() {
                break;
            }
        }
        Ok(())
    });
    let start = Instant::now();
    let mut first_pts = None;
    let mut last_pts = None;
    let mut scheduled = 0u64;
    let mut dropped = 0u64;
    let mut sends = JoinSet::new();
    while let Some(unit) = rx.recv().await {
        ensure!(
            last_pts.is_none_or(|pts| unit.pts > pts),
            "IVF timestamps must increase"
        );
        last_pts = Some(unit.pts);
        let ticks = unit.pts - *first_pts.get_or_insert(unit.pts);
        let timebase = u128::from(ticks) * u128::from(header.fps_den);
        let nanoseconds = timebase * 1_000_000_000 / u128::from(header.fps_num);
        let due = start
            .checked_add(Duration::from_nanos(u64::try_from(nanoseconds)?))
            .context("invalid IVF timestamp")?;
        tokio::select! {
            () = sleep_until(due) => {},
            reason = conn.closed() => anyhow::bail!("media session ended: {reason}"),
        }
        let clock_90khz = (timebase * 90_000 / u128::from(header.fps_num)) as u32;
        let seq = scheduled as u8;
        scheduled += 1;
        while let Some(sent) = sends.try_join_next() {
            if !matches!(sent, Ok(Ok(()))) {
                dropped += 1;
            }
        }
        if sends.len() >= 16 {
            dropped += 1;
            continue;
        }
        let data = media::encode_av1(track, seq, clock_90khz, unit.is_keyframe, &unit.payload)?;
        let publisher = conn.clone();
        let mut deadline = due + Duration::from_millis(75);
        if scheduled == 1 && unit.is_keyframe {
            deadline += frame::FIRST_KEYFRAME_GRACE;
        }
        sends.spawn(async move { frame::send_video(&publisher, data, deadline).await });
    }
    reading.await??;
    ensure!(scheduled > 0, "IVF has no frames");
    while let Some(sent) = sends.join_next().await {
        if !matches!(sent, Ok(Ok(()))) {
            dropped += 1;
        }
    }
    conn.close(0u8.into(), b"end of fixture");
    endpoint.wait_idle().await;
    println!("track={track} av1_frames={scheduled} upload_deadlines_missed={dropped}");
    Ok(())
}
