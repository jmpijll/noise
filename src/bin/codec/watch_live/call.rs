//! Bidirectional Opus between two authenticated members during a timed watch.
use super::*;
use crate::opus_voice;
use quinn::{Connection, Endpoint};
use serde_json::Value;

struct Peer {
    endpoint: Endpoint,
    connection: Connection,
    member_id: i64,
}

async fn join(login: &Login, channel: i64, role: Value) -> Result<Peer> {
    let (endpoint, connection) = client::connect_with(
        &login.address,
        invite::parse_pin(&login.pin)?,
        login.transport.with_env_override()?,
    )
    .await?;
    let who = member_request(
        &connection,
        &login.session,
        "account",
        json!({"op":"whoami"}),
    )
    .await?;
    let member_id = who["member_id"]
        .as_i64()
        .context("missing voice participant ID")?;
    let mut role = role;
    if who["media_audio_sources"] == true && role["kind"] == "audio" {
        role["audio_source"] = json!(noise_relay::rtc::AudioSource::Microphone);
    }
    member_request(
        &connection,
        &login.session,
        "media",
        json!({"channel":channel,"role":role}),
    )
    .await?;
    Ok(Peer {
        endpoint,
        connection,
        member_id,
    })
}

pub(super) struct Call {
    tracks: [u8; 2],
    peers: [Peer; 4],
    pub members: [i64; 2],
}

impl Call {
    pub async fn open(a: &Login, b: &Login, channel: i64, tracks: [u8; 2]) -> Result<Self> {
        ensure!(
            a.pin == b.pin,
            "both voice participants must use the same server"
        );
        let [forward, reverse] = tracks;
        let publish = |track| json!({"kind":"audio","track":track,"codec":"opus"});
        let watch = |track| json!({"kind":"watch","tracks":[track]});
        let (pa, wb, pb, wa) = tokio::join!(
            join(a, channel, publish(forward)),
            join(b, channel, watch(forward)),
            join(b, channel, publish(reverse)),
            join(a, channel, watch(reverse))
        );
        let joined = [pa, wb, pb, wa];
        if joined.iter().any(Result::is_err) {
            drain(joined.iter().filter_map(|result| result.as_ref().ok())).await;
        }
        let [pa, wb, pb, wa] = joined;
        let (pa, wb, pb, wa) = (pa?, wb?, pb?, wa?);
        let distinct = pa.member_id == wa.member_id
            && pb.member_id == wb.member_id
            && pa.member_id != pb.member_id;
        let call = Self {
            tracks,
            members: [pa.member_id, pb.member_id],
            peers: [pa, wb, pb, wa],
        };
        if !distinct {
            call.close_gracefully().await;
            anyhow::bail!("the voice call requires two distinct authenticated members");
        }
        Ok(call)
    }

    pub async fn measure(&self, start: Instant, seconds: u32) -> Result<[opus_voice::Report; 2]> {
        opus_voice::measure_with_tail(self.paths(), self.tracks, start, 0, seconds, 0).await
    }

    /// As `measure`, with voice running continuously for
    /// [`opus_voice::POST_SAMPLE_TAIL_SECONDS`] after the sample (the game-audio
    /// switch tail). Primary fields are unchanged; see `Report::post_sample_tail`.
    pub async fn measure_with_switch_tail(
        &self,
        start: Instant,
        seconds: u32,
    ) -> Result<[opus_voice::Report; 2]> {
        opus_voice::measure_with_tail(
            self.paths(),
            self.tracks,
            start,
            0,
            seconds,
            opus_voice::POST_SAMPLE_TAIL_SECONDS,
        )
        .await
    }

    fn paths(&self) -> [(Connection, Connection); 2] {
        let [pa, wb, pb, wa] = &self.peers;
        [
            (pa.connection.clone(), wb.connection.clone()),
            (pb.connection.clone(), wa.connection.clone()),
        ]
    }

    pub async fn close_gracefully(&self) {
        drain(&self.peers).await;
    }
}

// Keep the TCP carriers alive long enough to flush the encrypted close.
async fn drain<'a>(peers: impl IntoIterator<Item = &'a Peer>) {
    let mut pending = JoinSet::new();
    for peer in peers {
        peer.endpoint.close(0u8.into(), b"voice observation ended");
        let endpoint = peer.endpoint.clone();
        pending.spawn(async move { endpoint.wait_idle().await });
    }
    let _ = timeout(Duration::from_secs(2), async {
        while pending.join_next().await.is_some() {}
    })
    .await;
}

impl Drop for Call {
    fn drop(&mut self) {
        for peer in &self.peers {
            peer.endpoint.close(0u8.into(), b"voice observation ended");
        }
    }
}
