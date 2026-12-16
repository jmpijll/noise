use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use quinn::Connection;
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

pub const MAX_FRAME: usize = 2 * 1024 * 1024;
pub const CALIBRATION_AV1_V1: u8 = 1;
pub const FIRST_KEYFRAME_GRACE: std::time::Duration = std::time::Duration::from_millis(150);

/// Accept the next frame when a viewer uses one shared or two independent video connections.
pub async fn accept(
    first: &Connection,
    second: Option<&Connection>,
) -> Result<quinn::RecvStream, quinn::ConnectionError> {
    match second {
        Some(other) => tokio::select! {
            result = first.accept_uni() => result,
            result = other.accept_uni() => result,
        },
        None => first.accept_uni().await,
    }
}

// Unstructured frame streams are also supported. Only interpret flags on
// recognized envelopes, and never use the publisher's hints for authorization.
pub(crate) fn video_keyframe(data: &[u8]) -> Option<bool> {
    use crate::rtc::media::{AV1, FLAG_KEYFRAME, H264, H265, VIDEO_HEADER, VP8, VP9};
    let flags = *data.get(2)?;
    let valid = match data[1] {
        VP8 | AV1 | H264 | H265 | VP9 => {
            data.len() > VIDEO_HEADER && flags & !FLAG_KEYFRAME == 0
        }
        CALIBRATION_AV1_V1 => {
            data.len() > 32
                && data[3] == 0
                && flags & !0x0f == 0
                && u32::from_be_bytes(data[28..32].try_into().ok()?) as usize == data.len() - 32
        }
        _ => false,
    };
    valid.then_some(flags & FLAG_KEYFRAME != 0)
}

/// Each frame has its own stream, so recovery of a lost chunk does not order
/// later frames behind it. Stop retransmitting a frame past its deadline.
pub async fn send(connection: &Connection, data: Bytes, deadline: Instant) -> Result<()> {
    send_with_hint(connection, data, deadline, None).await
}

/// Send a codec-framed unit, scheduling its keyframes ahead of its deltas.
pub async fn send_video(connection: &Connection, data: Bytes, deadline: Instant) -> Result<()> {
    send_video_confirmed(connection, data, deadline)
        .await
        .map(|_| ())
}

/// The payload still has to enter the transport by its deadline. A publisher
/// can wait briefly for the relay's acknowledgement without resetting a
/// reference frame already crossing the link. Returns true for a late ACK.
pub async fn send_video_confirmed(
    connection: &Connection,
    data: Bytes,
    deadline: Instant,
) -> Result<bool> {
    let keyframe = video_keyframe(&data);
    let ack_grace = if keyframe.is_some() {
        video_ack_grace(connection.rtt(), deadline.saturating_duration_since(Instant::now()))
    } else {
        std::time::Duration::ZERO
    };
    send_inner(connection, data, deadline, keyframe, ack_grace).await
}

fn video_ack_grace(rtt: Duration, remaining: Duration) -> Duration {
    // A locally delayed frame may have only a few ms left at submission.
    // Allow serialization as well as a round trip before resetting a stream
    // already written. Neither the write deadline nor the 25 ms cap moves.
    let serialization = Duration::from_millis(10).saturating_sub(remaining);
    rtt.saturating_add(serialization).min(Duration::from_millis(25))
}

pub(crate) async fn send_with_hint(
    connection: &Connection,
    data: Bytes,
    deadline: Instant,
    keyframe: Option<bool>,
) -> Result<()> {
    send_inner(
        connection,
        data,
        deadline,
        keyframe,
        std::time::Duration::ZERO,
    )
    .await
    .map(|_| ())
}

async fn send_inner(
    connection: &Connection,
    data: Bytes,
    deadline: Instant,
    keyframe: Option<bool>,
    ack_grace: std::time::Duration,
) -> Result<bool> {
    ensure!(
        (2..=MAX_FRAME).contains(&data.len()),
        "invalid frame length"
    );
    ensure!(Instant::now() < deadline, "frame already expired");
    let mut stream = timeout_at(deadline, connection.open_uni()).await??;
    // Native VP8/AV1 and the AV1 calibration envelope use bit zero in the
    // flags byte for a random-access frame. Send these ahead of dependent
    // frames; leave control streams at Quinn's higher default priority.
    if let Some(keyframe) = keyframe {
        stream.set_priority(if keyframe { -1 } else { -2 })?;
    }
    let sent = timeout_at(deadline, stream.write_chunk(data)).await;
    if sent.is_err() {
        let _ = stream.reset(3u8.into());
    }
    sent.context("frame write deadline elapsed")??;
    stream.finish()?;
    let confirmed = timeout_at(deadline + ack_grace, stream.stopped()).await;
    if confirmed.is_err() {
        let _ = stream.reset(3u8.into());
    }
    ensure!(
        confirmed
            .context("frame delivery deadline elapsed")??
            .is_none(),
        "receiver stopped the frame"
    );
    Ok(!ack_grace.is_zero() && Instant::now() > deadline)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtc::media;

    #[test]
    fn short_video_budget_allows_serialization_within_existing_ack_cap() {
        let ms = Duration::from_millis;
        assert_eq!(video_ack_grace(ms(10), ms(65)), ms(10));
        assert_eq!(video_ack_grace(ms(10), ms(2)), ms(18));
        assert_eq!(video_ack_grace(ms(22), ms(1)), ms(25));
        assert_eq!(video_ack_grace(ms(80), ms(65)), ms(25));
    }

    #[test]
    fn recognizes_only_complete_video_headers_and_valid_calibration_lengths() {
        for codec in [media::AV1, media::VP8, media::H264, media::H265, media::VP9] {
            let mut frame = [4, codec, 1, 20, 0, 0, 0, 8, 42];
            assert_eq!(video_keyframe(&frame), Some(true));
            frame[2] = 0;
            assert_eq!(video_keyframe(&frame), Some(false));
            frame[2] = 2;
            assert_eq!(video_keyframe(&frame), None);
            assert_eq!(video_keyframe(&frame[..8]), None);
        }
        let mut calibration = [0u8; 33];
        calibration[1] = CALIBRATION_AV1_V1;
        calibration[2] = 0x0f;
        calibration[31] = 1;
        assert_eq!(video_keyframe(&calibration), Some(true));
        calibration[2] = 0x0e;
        assert_eq!(video_keyframe(&calibration), Some(false));
        calibration[3] = 1;
        assert_eq!(video_keyframe(&calibration), None);
        calibration[3] = 0;
        calibration[31] = 2;
        assert_eq!(video_keyframe(&calibration), None);
        assert_eq!(video_keyframe(&[]), None);
        assert_eq!(video_keyframe(&[1, 0xff, 0]), None);
    }
}
