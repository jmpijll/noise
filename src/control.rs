//! Reliable, bounded control requests on an already authenticated native connection.
use anyhow::{Result, ensure};
use quinn::Connection;
use tokio::time::{Duration, timeout};

pub(crate) const SUBSCRIBE: u8 = 1;
pub(crate) const KEYFRAME: u8 = 2;
pub(crate) const NEXT_KEYFRAME: u8 = 3;
pub(crate) const VIDEO_TARGET: u8 = 4;
pub(crate) const NEXT_VIDEO_UPDATE: u8 = 6;
pub(crate) const VIEWER_HINT: u8 = 7;
pub const MAX_TRACKS: usize = 64;
pub(crate) const IO_TIMEOUT: Duration = Duration::from_secs(5);

async fn request(connection: &Connection, message: &[u8]) -> Result<()> {
    let (mut tx, mut rx) = connection.open_bi().await?;
    tx.write_all(message).await?;
    tx.finish()?;
    ensure!(rx.read_to_end(2).await? == b"OK", "control request denied");
    Ok(())
}

/// Atomically replace this viewer's requested set from the client's perspective:
/// the reply means all routing updates have been applied. Empty pauses viewing.
pub async fn subscribe(connection: &Connection, tracks: &[u8]) -> Result<()> {
    ensure!(tracks.len() <= MAX_TRACKS, "too many subscriptions");
    let mut message = vec![SUBSCRIBE];
    message.extend_from_slice(tracks);
    timeout(IO_TIMEOUT, request(connection, &message)).await?
}

pub async fn request_keyframe(connection: &Connection, track: u8) -> Result<()> {
    timeout(IO_TIMEOUT, request(connection, &[KEYFRAME, track])).await?
}

/// A publisher can wait during idle periods. Multiple requests for a fresh
/// picture coalesce until the publisher consumes them.
pub async fn next_keyframe(connection: &Connection) -> Result<()> {
    request(connection, &[NEXT_KEYFRAME]).await
}

/// Refresh the effective encoder bitrate when membership or host capacity
/// changes. Keep the user's requested value for subsequent refreshes.
pub async fn video_target(connection: &Connection, requested_kbps: u32) -> Result<u32> {
    timeout(IO_TIMEOUT, async {
        let (mut tx, mut rx) = connection.open_bi().await?;
        let mut request = [VIDEO_TARGET; 5];
        request[1..].copy_from_slice(&requested_kbps.to_be_bytes());
        tx.write_all(&request).await?;
        tx.finish()?;
        let bytes = rx.read_to_end(4).await?;
        Ok(u32::from_be_bytes(bytes.as_slice().try_into()?))
    })
    .await?
}

/// Advisory browser downlink estimate for the calling publisher's track.
/// Zero on the wire means no fresh estimate. This never changes the grant.
pub async fn viewer_hint(connection: &Connection) -> Result<Option<u32>> {
    read_hint(connection, &[VIEWER_HINT]).await
}

/// Only a sender that will apply an early rate cut may opt in. Send this
/// form only when the host advertised adaptive_viewer_feedback at join.
pub async fn adaptive_viewer_hint(connection: &Connection) -> Result<Option<u32>> {
    read_hint(connection, &[VIEWER_HINT, 1]).await
}

async fn read_hint(connection: &Connection, message: &[u8]) -> Result<Option<u32>> {
    timeout(IO_TIMEOUT, async {
        let (mut tx, mut rx) = connection.open_bi().await?;
        tx.write_all(message).await?;
        tx.finish()?;
        let bytes = rx.read_to_end(4).await?;
        let kbps = u32::from_be_bytes(bytes.as_slice().try_into()?);
        Ok((kbps > 0).then_some(kbps))
    }).await?
}

/// Wait for a viewer's keyframe request or a change from the currently
/// applied allocation. A rate-only change preserves the encoder's GOP.
pub async fn next_video_update(
    connection: &Connection,
    requested_kbps: u32,
    applied_kbps: u32,
) -> Result<(bool, u32)> {
    let (mut tx, mut rx) = connection.open_bi().await?;
    let mut request = [NEXT_VIDEO_UPDATE; 9];
    request[1..5].copy_from_slice(&requested_kbps.to_be_bytes());
    request[5..].copy_from_slice(&applied_kbps.to_be_bytes());
    tx.write_all(&request).await?;
    tx.finish()?;
    let bytes = rx.read_to_end(5).await?;
    ensure!(
        bytes.len() == 5 && bytes[0] <= 1,
        "invalid video update response"
    );
    Ok((bytes[0] == 1, u32::from_be_bytes(bytes[1..].try_into()?)))
}
