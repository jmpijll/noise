//! Soundboard playback through the real host: every playback connects through
//! one shared loopback endpoint and reads its clip in batches of chunks.
use std::collections::{BTreeSet, HashMap};

use super::*;

/// `frames` Opus silence frames, length-prefixed as the browser encoder packs them.
fn opus_frames(frames: usize) -> Vec<u8> {
    let mut stream = Vec::new();
    for _ in 0..frames {
        let pkt: [u8; 3] = [0xF8, 0xFF, 0xFE];
        stream.extend_from_slice(&(pkt.len() as u16).to_le_bytes());
        stream.extend_from_slice(&pkt);
    }
    stream
}

/// Upload and commit a clip whose stream is split into `chunks`.
async fn upload_clip(
    client: &Client,
    session: &str,
    name: &str,
    frames: usize,
    chunks: &[&[u8]],
) -> Result<i64> {
    let duration_ms = frames as u64 * 20;
    let began = ok(client
        .call(
            Some(session),
            "account",
            json!({"op": "begin_soundboard_upload", "name": name, "duration_ms": duration_ms}),
        )
        .await?);
    let clip_id = began["clip_id"].as_i64().context("clip id")?;
    for (index, chunk) in chunks.iter().enumerate() {
        let data_b64 = base64::engine::general_purpose::STANDARD.encode(chunk);
        ok(client
            .call(
                Some(session),
                "account",
                json!({"op": "upload_soundboard_chunk", "clip_id": clip_id, "chunk_index": index, "data_b64": data_b64}),
            )
            .await?);
    }
    ok(client
        .call(
            Some(session),
            "account",
            json!({"op": "commit_soundboard_upload", "clip_id": clip_id, "frame_count": frames, "duration_ms": duration_ms}),
        )
        .await?);
    Ok(clip_id)
}

async fn play(client: &Client, session: &str, channel: i64, clip_id: i64) -> Result<Value> {
    client
        .call(
            Some(session),
            "soundboard",
            json!({"op": "play", "channel_id": channel, "clip_id": clip_id}),
        )
        .await
}

async fn active_playbacks(client: &Client, session: &str, channel: i64) -> Result<usize> {
    let presence = ok(client
        .call(Some(session), "presence", json!({"channel": channel}))
        .await?);
    Ok(presence["soundboards"]
        .as_array()
        .context("soundboards")?
        .len())
}

/// Eight overlapping plays started at once all get their own track and play
/// over the one shared loopback endpoint; a clip of many chunks plays every
/// frame across its read batches; the host still stops cleanly mid-playback.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_soundboard_plays_share_the_loopback_endpoint_and_stop_cleanly() -> Result<()> {
    bounded(async {
        let (_temp, dir, owner_invite) = bootstrap()?;
        let host = Host::start(&dir, None).await?;
        let client = Client::connect(&host).await?;
        let alice = random_secret();
        ok(client
            .call(
                None,
                "account",
                join_command(&owner_invite, &alice, "Alice"),
            )
            .await?);
        let (bob, _) = new_member(&host, &client, &alice, "Bob").await?;
        let channels = ok(client
            .call(Some(&alice), "account", json!({"op": "list_channels"}))
            .await?);
        let voice = channels["channels"]
            .as_array()
            .context("channels")?
            .iter()
            .find(|c| c["kind"] == "voice")
            .context("voice channel")?["channel_id"]
            .as_i64()
            .context("voice id")?;

        // A 5 s clip whose chunk boundaries split frames, so playback must
        // carry partial frames from one chunk into the next.
        let long = opus_frames(250);
        let (a, rest) = long.split_at(301);
        let (b, c) = rest.split_at(450);
        let long_clip = upload_clip(&client, &alice, "Long", 250, &[a, b, c]).await?;

        // Eight overlapping plays at once (four per member, under the rate limit).
        let mut plays = tokio::task::JoinSet::new();
        for i in 0..8 {
            let conn = client.conn.clone();
            let session = if i % 2 == 0 {
                alice.clone()
            } else {
                bob.clone()
            };
            plays.spawn(async move {
                call(
                    &conn,
                    Some(&session),
                    "soundboard",
                    json!({"op": "play", "channel_id": voice, "clip_id": long_clip}),
                )
                .await
            });
        }
        let mut tracks = BTreeSet::new();
        while let Some(reply) = plays.join_next().await {
            let reply = ok(reply??);
            assert_eq!(reply["playing"], true);
            tracks.insert(reply["track"].as_u64().context("track")?);
        }
        assert_eq!(tracks.len(), 8, "every overlapping play gets its own track");
        assert!(tracks.iter().all(|t| (240..=254).contains(t)));
        assert_eq!(active_playbacks(&client, &bob, voice).await?, 8);
        let over_cap = play(&client, &alice, voice, long_clip).await?;
        assert_eq!(over_cap["error"], "conflict:soundboard_limit");

        // Every playback is sending audio.
        let watch = media(&host, &bob, voice, json!({"kind": "watch", "tracks": []})).await?;
        let wanted: Vec<u8> = tracks.iter().map(|&t| t as u8).collect();
        control::subscribe(&watch.conn, &wanted).await?;
        let mut heard = BTreeSet::new();
        let deadline = Instant::now() + WAIT;
        while heard.len() < wanted.len() && Instant::now() < deadline {
            let dgram = timeout(WAIT, watch.conn.read_datagram()).await??;
            heard.insert(dgram[0]);
        }
        assert_eq!(heard, wanted.iter().copied().collect::<BTreeSet<_>>());

        ok(client
            .call(
                Some(&bob),
                "soundboard",
                json!({"op": "stop", "channel_id": voice}),
            )
            .await?);
        assert_eq!(active_playbacks(&client, &bob, voice).await?, 0);
        watch.close();

        // 40 one-frame chunks (three read batches) play every frame in order.
        let short = opus_frames(40);
        let chunks: Vec<&[u8]> = short.chunks(5).collect();
        let batched_clip = upload_clip(&client, &alice, "Batched", 40, &chunks).await?;
        let watch = media(&host, &alice, voice, json!({"kind": "watch", "tracks": []})).await?;
        let played = ok(play(&client, &bob, voice, batched_clip).await?);
        let track = played["track"].as_u64().context("track")? as u8;
        control::subscribe(&watch.conn, &[track]).await?;
        let mut frames: HashMap<u8, usize> = HashMap::new();
        let deadline = Instant::now() + WAIT;
        while active_playbacks(&client, &alice, voice).await? > 0 && Instant::now() < deadline {
            if let Ok(Ok(dgram)) =
                timeout(Duration::from_millis(50), watch.conn.read_datagram()).await
            {
                *frames.entry(dgram[0]).or_default() += 1;
            }
        }
        while let Ok(Ok(dgram)) =
            timeout(Duration::from_millis(200), watch.conn.read_datagram()).await
        {
            *frames.entry(dgram[0]).or_default() += 1;
        }
        // The subscription can miss the first frames after the 60 ms lead-in,
        // never the later batches.
        let heard = frames.get(&track).copied().unwrap_or(0);
        assert!(
            (30..=40).contains(&heard),
            "heard {heard} of 40 frames across three chunk batches"
        );
        watch.close();

        // The pre-connected spare left by the last play outlives the host's
        // 5 s pre-admission deadline; the next play still starts.
        sleep(Duration::from_millis(5_500)).await;
        let late = ok(play(&client, &bob, voice, batched_clip).await?);
        assert_eq!(late["playing"], true);
        ok(client
            .call(
                Some(&bob),
                "soundboard",
                json!({"op": "stop", "channel_id": voice}),
            )
            .await?);

        // Stop the host while a playback is live on the shared endpoint.
        ok(play(&client, &alice, voice, long_clip).await?);
        assert_eq!(active_playbacks(&client, &alice, voice).await?, 1);
        client.close();
        host.stop().await
    })
    .await
}
