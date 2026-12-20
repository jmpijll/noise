use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use quinn::Connection;
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

pub const MAX_FRAME: usize = 2 * 1024 * 1024;
pub const CALIBRATION_AV1_V1: u8 = 1;
pub const FIRST_KEYFRAME_GRACE: std::time::Duration = std::time::Duration::from_millis(150);
pub(crate) const FRAME_BUDGET: Duration = Duration::from_millis(75);
const DEFAULT_KEYFRAME_RATE_KBPS: u32 = 15_000;
const MIN_CWND_BYTES: usize = 12 * 1024;
const MAX_CWND_ROUNDS: usize = 8;
const LARGE_KEYFRAME_BYTES: usize = 96 * 1024;
const PEER_ACK_DELAY: Duration = Duration::from_millis(25);
const MAX_ACK_GRACE: Duration = Duration::from_millis(175);
const MAX_KEYFRAME_ACK_GRACE: Duration = Duration::from_millis(225);
const LAN_RTT_ALLOWANCE: Duration = Duration::from_millis(25);
const MAX_WAN_RTT_SHIFT: Duration = Duration::from_millis(150);

/// Result of forwarding a frame from the relay to a subscriber.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ForwardOutcome {
    /// Peer acknowledged all bytes and FIN within the bounded ACK window.
    Confirmed,
    /// All bytes entered QUIC and FIN was queued before the write deadline,
    /// but the peer's ACK did not arrive before the bounded ACK wait elapsed.
    /// The stream was reset to bound memory and retransmission lifetime;
    /// delivery is neither confirmed as success nor treated as a write drop.
    Unconfirmed,
}

enum SendResult {
    Confirmed { late: bool },
    Unconfirmed,
}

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

/// Fast prefix check used while reading a video stream from a publisher so
/// subsequent large keyframes can claim the bounded keyframe read budget
/// without waiting for the entire payload. Full validation still runs in
/// [`video_keyframe`] once the frame is complete.
pub(crate) fn video_keyframe_prefix(data: &[u8]) -> bool {
    use crate::rtc::media::{AV1, FLAG_KEYFRAME, H264, H265, VP8, VP9};
    let Some(&flags) = data.get(2) else {
        return false;
    };
    match data[1] {
        VP8 | AV1 | H264 | H265 | VP9 => flags == FLAG_KEYFRAME,
        CALIBRATION_AV1_V1 => {
            data.get(3) == Some(&0) && flags & !0x0f == 0 && flags & FLAG_KEYFRAME != 0
        }
        _ => false,
    }
}

/// Bounded extra serialization time for a subsequent large video keyframe
/// (> 96 KiB) based on both QUIC congestion-window rounds (`ceil(bytes / cwnd)
/// * min_rtt`) and conservative wire serialization time. Small keyframes
/// (<= 96 KiB) receive zero extra time so stalled links still hit backpressure
/// promptly; large keyframes are strictly capped at [`FIRST_KEYFRAME_GRACE`].
pub(crate) fn keyframe_extra_budget(
    bytes: usize,
    min_rtt: Duration,
    cwnd: u64,
    base_budget: Duration,
) -> Duration {
    if bytes <= LARGE_KEYFRAME_BYTES {
        return Duration::ZERO;
    }
    let cwnd_bytes = (cwnd as usize).max(MIN_CWND_BYTES);
    let rounds = bytes.div_ceil(cwnd_bytes).min(MAX_CWND_ROUNDS) as u32;
    let cwnd_time = min_rtt.saturating_mul(rounds);
    let wire_time = Duration::from_millis(
        (bytes as u64).saturating_mul(12) / u64::from(DEFAULT_KEYFRAME_RATE_KBPS),
    );
    let target = cwnd_time
        .max(wire_time)
        .min(FRAME_BUDGET + FIRST_KEYFRAME_GRACE);
    target.saturating_sub(base_budget).min(FIRST_KEYFRAME_GRACE)
}

/// Each frame has its own stream, so recovery of a lost chunk does not order
/// later frames behind it. Stop retransmitting a frame past its deadline.
pub async fn send(connection: &Connection, data: Bytes, deadline: Instant) -> Result<()> {
    match send_inner(
        connection,
        data,
        deadline,
        deadline,
        None,
        Duration::ZERO,
        Duration::ZERO,
    )
    .await?
    {
        SendResult::Confirmed { .. } => Ok(()),
        SendResult::Unconfirmed => bail!("frame delivery deadline elapsed"),
    }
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
    let now = Instant::now();
    let keyframe = video_keyframe(&data);
    let path = connection.stats().path;
    let remaining = deadline.saturating_duration_since(now);
    let write_deadline = if now < deadline && keyframe == Some(true) {
        deadline + keyframe_extra_budget(data.len(), path.min_rtt, path.cwnd, remaining)
    } else {
        deadline
    };
    let ack_grace = if keyframe.is_some() {
        video_ack_grace(
            path.min_rtt,
            path.cwnd,
            data.len(),
            write_deadline.saturating_duration_since(now),
            keyframe,
        )
    } else {
        Duration::ZERO
    };
    match send_inner(
        connection,
        data,
        write_deadline,
        deadline,
        keyframe,
        ack_grace,
        path.min_rtt,
    )
    .await?
    {
        SendResult::Confirmed { late } => Ok(late),
        SendResult::Unconfirmed => bail!("frame delivery deadline elapsed"),
    }
}

fn video_ack_grace(
    min_rtt: Duration,
    cwnd: u64,
    bytes: usize,
    remaining: Duration,
    keyframe: Option<bool>,
) -> Duration {
    // Once all bytes enter QUIC before the write deadline, transmission over
    // an app-limited congestion window takes ceil(bytes / cwnd) round trips
    // plus one round for ACK/pacing behind a higher-priority stream and RFC
    // 9000 peer ACK delay. Keep the write deadline unchanged and cap the wait.
    let cwnd_bytes = (cwnd as usize).max(MIN_CWND_BYTES);
    let rounds = bytes
        .div_ceil(cwnd_bytes)
        .clamp(1, MAX_CWND_ROUNDS)
        .saturating_add(1) as u32;
    let serialization = Duration::from_millis(10).saturating_sub(remaining);
    let cap = if keyframe == Some(true) {
        MAX_KEYFRAME_ACK_GRACE
    } else {
        MAX_ACK_GRACE
    };
    min_rtt
        .saturating_mul(rounds)
        .saturating_add(PEER_ACK_DELAY)
        .saturating_add(serialization)
        .min(cap)
}

fn is_late_ack(
    completed: Instant,
    deadline: Instant,
    min_rtt: Duration,
    ack_grace: Duration,
) -> bool {
    if ack_grace.is_zero() {
        return false;
    }
    // Shift only by unloaded propagation RTT (`min_rtt`) beyond LAN allowance
    // so queue buildup still triggers a late-ACK signal for the uplink controller.
    let wan_shift = min_rtt
        .saturating_sub(LAN_RTT_ALLOWANCE)
        .min(MAX_WAN_RTT_SHIFT);
    completed > deadline + wan_shift
}

pub(crate) async fn send_with_hint(
    connection: &Connection,
    data: Bytes,
    deadline: Instant,
    keyframe: Option<bool>,
) -> Result<ForwardOutcome> {
    let path = connection.stats().path;
    let remaining = deadline.saturating_duration_since(Instant::now());
    let ack_grace = video_ack_grace(path.min_rtt, path.cwnd, data.len(), remaining, keyframe);
    match send_inner(
        connection,
        data,
        deadline,
        deadline,
        keyframe,
        ack_grace,
        path.min_rtt,
    )
    .await?
    {
        SendResult::Confirmed { .. } => Ok(ForwardOutcome::Confirmed),
        SendResult::Unconfirmed => Ok(ForwardOutcome::Unconfirmed),
    }
}

async fn send_inner(
    connection: &Connection,
    data: Bytes,
    write_deadline: Instant,
    late_deadline: Instant,
    keyframe: Option<bool>,
    ack_grace: Duration,
    min_rtt: Duration,
) -> Result<SendResult> {
    ensure!(
        (2..=MAX_FRAME).contains(&data.len()),
        "invalid frame length"
    );
    ensure!(Instant::now() < write_deadline, "frame already expired");
    let mut stream = timeout_at(write_deadline, connection.open_uni()).await??;
    // Native VP8/AV1 and the AV1 calibration envelope use bit zero in the
    // flags byte for a random-access frame. Send these ahead of dependent
    // frames; leave control streams at Quinn's higher default priority.
    if let Some(keyframe) = keyframe {
        stream.set_priority(if keyframe { -1 } else { -2 })?;
    }
    let sent = timeout_at(write_deadline, stream.write_chunk(data)).await;
    if sent.is_err() {
        let _ = stream.reset(3u8.into());
    }
    sent.context("frame write deadline elapsed")??;
    stream.finish()?;
    let confirmed = timeout_at(write_deadline + ack_grace, stream.stopped()).await;
    match confirmed {
        Ok(Ok(None)) => Ok(SendResult::Confirmed {
            late: is_late_ack(Instant::now(), late_deadline, min_rtt, ack_grace),
        }),
        Ok(Ok(Some(_))) => bail!("receiver stopped the frame"),
        Ok(Err(err)) => Err(err.into()),
        Err(_) => {
            let _ = stream.reset(3u8.into());
            Ok(SendResult::Unconfirmed)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtc::media;

    #[test]
    fn video_ack_grace_scales_with_cwnd_rounds_and_min_rtt_within_caps() {
        let ms = Duration::from_millis;
        // Loopback stays tight regardless of burst size.
        assert_eq!(
            video_ack_grace(ms(1), 24 * 1024, 48 * 1024, ms(65), Some(false)),
            ms(28)
        );
        // Single-round LAN delta with normal vs short local budget.
        assert_eq!(
            video_ack_grace(ms(10), 64 * 1024, 16 * 1024, ms(65), Some(false)),
            ms(45)
        );
        assert_eq!(
            video_ack_grace(ms(10), 64 * 1024, 16 * 1024, ms(2), Some(false)),
            ms(53)
        );
        // Multi-round app-limited 48 KB delta at 30 ms min_rtt (2 cwnd rounds + 1 = 3).
        assert_eq!(
            video_ack_grace(ms(30), 24 * 1024, 48 * 1024, ms(65), Some(false)),
            ms(115)
        );
        // WAN deltas hit the strict 175 ms delta ACK cap.
        assert_eq!(
            video_ack_grace(ms(80), 64 * 1024, 48 * 1024, ms(65), Some(false)),
            MAX_ACK_GRACE
        );
        assert_eq!(
            video_ack_grace(ms(120), 64 * 1024, 48 * 1024, ms(65), Some(false)),
            MAX_ACK_GRACE
        );
        // Large keyframes can use up to the 225 ms keyframe ACK cap, never unbounded.
        assert_eq!(
            video_ack_grace(ms(30), 30 * 1024, 180 * 1024, ms(150), Some(true)),
            MAX_KEYFRAME_ACK_GRACE
        );
        assert_eq!(
            video_ack_grace(ms(500), 12 * 1024, 500 * 1024, ms(1), Some(true)),
            MAX_KEYFRAME_ACK_GRACE
        );
    }

    #[test]
    fn late_ack_uses_min_rtt_against_caller_deadline() {
        let ms = Duration::from_millis;
        let deadline = Instant::now();
        // Zero ACK grace never reports a late ACK.
        assert!(!is_late_ack(deadline + ms(10), deadline, ms(10), Duration::ZERO));
        // On LAN (<= 25 ms min_rtt), anything past the caller's deadline is late.
        assert!(!is_late_ack(deadline, deadline, ms(10), ms(45)));
        assert!(is_late_ack(deadline + ms(1), deadline, ms(10), ms(45)));
        // On 120 ms WAN min_rtt, baseline propagation shift (95 ms) is on time;
        // genuine queue excess past that still reports late.
        assert!(!is_late_ack(deadline + ms(95), deadline, ms(120), MAX_ACK_GRACE));
        assert!(is_late_ack(deadline + ms(96), deadline, ms(120), MAX_ACK_GRACE));
        // Runaway min_rtt is capped at MAX_WAN_RTT_SHIFT (150 ms).
        assert!(!is_late_ack(deadline + ms(150), deadline, ms(400), MAX_ACK_GRACE));
        assert!(is_late_ack(deadline + ms(151), deadline, ms(400), MAX_ACK_GRACE));
    }

    #[test]
    fn keyframe_extra_budget_bounds_large_keyframes_and_keeps_small_ones_strict() {
        let ms = Duration::from_millis;
        // Small keyframes (<= 96 KiB) earn zero extra write time regardless of cwnd/RTT.
        assert_eq!(
            keyframe_extra_budget(64 * 1024 + 8, ms(120), 12 * 1024, FRAME_BUDGET),
            Duration::ZERO
        );
        assert_eq!(
            keyframe_extra_budget(96 * 1024, ms(120), 12 * 1024, FRAME_BUDGET),
            Duration::ZERO
        );
        // 180 KB keyframe on loopback (1 ms min_rtt) uses conservative wire floor (144 ms -> 69 ms extra).
        assert_eq!(
            keyframe_extra_budget(180_000, ms(1), 64 * 1024, FRAME_BUDGET),
            ms(69)
        );
        // 180 KB keyframe with small cwnd (24 KB) at 30 ms min_rtt needs 8 rounds -> capped at 225 ms (150 ms extra).
        assert_eq!(
            keyframe_extra_budget(180_000, ms(30), 24 * 1024, FRAME_BUDGET),
            FIRST_KEYFRAME_GRACE
        );
        // 500 KB 4K keyframe caps at FIRST_KEYFRAME_GRACE (150 ms extra = 225 ms total).
        assert_eq!(
            keyframe_extra_budget(500_000, ms(1), 64 * 1024, FRAME_BUDGET),
            FIRST_KEYFRAME_GRACE
        );
        // Oversized keyframes stay strictly capped at FIRST_KEYFRAME_GRACE.
        assert_eq!(
            keyframe_extra_budget(MAX_FRAME, ms(120), 12 * 1024, FRAME_BUDGET),
            FIRST_KEYFRAME_GRACE
        );
        // Already-generous deadlines never stack extra grace.
        assert_eq!(
            keyframe_extra_budget(500_000, ms(80), 24 * 1024, FRAME_BUDGET + FIRST_KEYFRAME_GRACE),
            Duration::ZERO
        );
        assert_eq!(
            keyframe_extra_budget(500_000, ms(80), 24 * 1024, ms(250)),
            Duration::ZERO
        );
    }

    #[test]
    fn recognizes_video_keyframe_prefixes() {
        for codec in [media::AV1, media::VP8, media::H264, media::H265, media::VP9] {
            assert!(video_keyframe_prefix(&[4, codec, 1, 0]));
            assert!(!video_keyframe_prefix(&[4, codec, 0, 0]));
            assert!(!video_keyframe_prefix(&[4, codec, 2, 0]));
        }
        assert!(video_keyframe_prefix(&[1, CALIBRATION_AV1_V1, 0x0f, 0]));
        assert!(!video_keyframe_prefix(&[1, CALIBRATION_AV1_V1, 0x0e, 0]));
        assert!(!video_keyframe_prefix(&[1, CALIBRATION_AV1_V1, 0x0f, 1]));
        assert!(!video_keyframe_prefix(&[1, media::VP8]));
        assert!(!video_keyframe_prefix(&[1, 0xff, 1, 0]));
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
