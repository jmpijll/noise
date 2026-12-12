//! Publishing over an authenticated native media connection.
use crate::{invite, product};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VideoColor {
    Sdr,
    Hdr,
    Unspecified,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct VideoFormat {
    pub width: u16,
    pub height: u16,
    pub fps: u16,
    pub color: VideoColor,
}

impl VideoFormat {
    pub(crate) fn check(self) -> Result<()> {
        ensure!(
            (2..=3840).contains(&self.width)
                && (2..=2160).contains(&self.height)
                && (1..=120).contains(&self.fps),
            crate::accounts::Denied::InvalidInput("format")
        );
        Ok(())
    }
}

pub async fn member_request(
    conn: &quinn::Connection,
    session: &str,
    area: &str,
    command: Value,
) -> Result<Value> {
    let request = json!({"session":session, "request":{"area":area, "command":command}});
    let reply: Value =
        serde_json::from_slice(&product::request(conn, &serde_json::to_vec(&request)?).await?)?;
    ensure!(
        reply["ok"] == true,
        "{area} request failed: {}",
        reply["error"]
    );
    Ok(reply["result"].clone())
}

/// Live AV1 media connection and control capabilities from the admission reply.
pub struct Av1Publisher {
    pub endpoint: quinn::Endpoint,
    pub connection: quinn::Connection,
    /// The host's `video_format` also takes a new frame rate (`format_fps`);
    /// an older host takes only a new geometry.
    pub fps_updates: bool,
    pub viewer_feedback: bool,
    track: u8,
    resize: Option<(super::Login, i64, u64)>,
}

impl Av1Publisher {
    /// Publish one AV1 track on its own pinned native connection. Use the
    /// advertised controls for grant updates and requests for a fresh keyframe.
    pub async fn join(
        login: &super::Login,
        channel: i64,
        track: u8,
        format: VideoFormat,
        ordered_video: bool,
    ) -> Result<Self> {
        Self::join_with_lane(login, channel, track, format, ordered_video, None).await
    }

    /// [`Self::join`], also reserving `audio_track` for this publication's
    /// audio with the video (a streaming host reserves both atomically;
    /// either lane taken is `track_busy`). `None` leaves the field out, so
    /// hosts without streaming accept the join unchanged.
    pub async fn join_with_lane(
        login: &super::Login,
        channel: i64,
        track: u8,
        format: VideoFormat,
        ordered_video: bool,
        audio_track: Option<u8>,
    ) -> Result<Self> {
        format.check()?;
        let pin = invite::parse_pin(&login.pin)?;
        let mode = login.transport.with_env_override()?;
        let (endpoint, conn) = if ordered_video {
            super::connect_video_publisher(&login.address, pin, mode).await?
        } else {
            super::connect_with(&login.address, pin, mode).await?
        };
        let mut role = json!({"kind":"video","track":track,"codec":"av1","format":format});
        if let Some(audio_track) = audio_track {
            role["audio_track"] = json!(audio_track);
        }
        let joined = member_request(
            &conn,
            &login.session,
            "media",
            json!({"channel":channel,"role":role}),
        )
        .await?;
        Ok(Self {
            endpoint,
            connection: conn,
            fps_updates: joined["format_fps"] == true,
            viewer_feedback: joined["viewer_feedback"] == true,
            track,
            resize: joined["format_generation"]
                .as_u64()
                .map(|generation| (login.clone(), channel, generation)),
        })
    }

    /// Declare the new coded geometry on the same publication before sending
    /// the first independent picture at that size. Requests to an older host
    /// fail explicitly, leaving the existing publication intact.
    pub async fn update_format(&self, format: VideoFormat) -> Result<()> {
        format.check()?;
        let (login, channel, generation) = self
            .resize
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("host does not support live video format updates"))?;
        ensure!(
            self.connection.close_reason().is_none(),
            "video publication ended"
        );
        let (_endpoint, control) = super::connect_with(
            &login.address,
            invite::parse_pin(&login.pin)?,
            login.transport.with_env_override()?,
        )
        .await?;
        member_request(&control, &login.session, "video_format",
                       json!({"channel":channel,"source":{"track":self.track,"generation":generation},"format":format})).await?;
        Ok(())
    }

    /// The authenticated video identity to pass to an associated game-audio sender.
    pub fn publication(&self) -> Option<super::playback::Publication> {
        self.resize
            .as_ref()
            .map(|(_, _, generation)| super::playback::Publication {
                track: self.track,
                generation: *generation,
            })
    }

    /// Send an encoded temporal unit in the native envelope. `timestamp` is
    /// the source's 90 kHz media clock. The absolute deadline bounds the send.
    pub async fn send_frame(
        &self,
        sequence: u8,
        timestamp: u32,
        keyframe: bool,
        payload: &[u8],
        deadline: tokio::time::Instant,
    ) -> Result<()> {
        self.send_confirmed(sequence, timestamp, keyframe, payload, deadline)
            .await
            .map(|_| ())
    }

    /// Returns true when the transport confirmed delivery during its ACK grace period.
    pub async fn send_confirmed(
        &self,
        sequence: u8,
        timestamp: u32,
        keyframe: bool,
        payload: &[u8],
        deadline: tokio::time::Instant,
    ) -> Result<bool> {
        let packet =
            crate::rtc::media::encode_av1(self.track, sequence, timestamp, keyframe, payload)?;
        crate::frame::send_video_confirmed(&self.connection, packet, deadline).await
    }
}
