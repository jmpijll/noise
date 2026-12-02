use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use tokio::{task::AbortHandle, time::Instant};

use crate::{accounts, client::publish::member_request, identity, rtc::media, transport};

use super::{Product, ServerEvent};

pub(super) struct ActiveClip {
    pub clip_id: i64,
    pub name: String,
    pub emoji: String,
    pub triggered_by: i64,
    pub track: u8,
    pub generation: u64,
    pub abort: AbortHandle,
}

#[derive(Default)]
pub(super) struct SoundboardState {
    active: Mutex<HashMap<i64, ActiveClip>>,
}

impl SoundboardState {
    pub fn active_json(&self, channel: i64) -> Option<Value> {
        let map = self.active.lock().unwrap();
        let a = map.get(&channel)?;
        Some(json!({
            "clip_id": a.clip_id,
            "name": a.name,
            "emoji": a.emoji,
            "triggered_by": a.triggered_by,
            "track": a.track,
            "generation": a.generation,
        }))
    }

    pub fn stop(&self, product: &Product, channel: i64) -> bool {
        let removed = self.active.lock().unwrap().remove(&channel);
        if let Some(prev) = removed {
            prev.abort.abort();
            product.emit(ServerEvent::Soundboard {
                channel_id: channel,
                clip_id: None,
            });
            true
        } else {
            false
        }
    }

    pub fn stop_all(&self) {
        let mut map = self.active.lock().unwrap();
        for (_, clip) in map.drain() {
            clip.abort.abort();
        }
    }
}

fn free_soundboard_track(product: &Product, channel: i64) -> Option<u8> {
    let peers = product.live.lock().unwrap();
    (250u8..=254u8).find(|&t| {
        !peers.values().any(|p| {
            p.channel == channel
                && p.connection.close_reason().is_none()
                && p.track.is_some_and(|(id, _)| id == t)
        })
    })
}

pub(super) async fn play(
    product: &Arc<Product>,
    session: String,
    member: i64,
    channel: i64,
    clip_id: i64,
) -> Result<Value> {
    let meta = product
        .with_db(move |db| accounts::load_soundboard_clip(db, clip_id))
        .await?;
    ensure!(
        meta.chunk_count > 0,
        accounts::Denied::InvalidInput("clip_id")
    );

    // Stop any existing soundboard clip in this voice channel first.
    product.soundboard.stop(product, channel);

    let track = free_soundboard_track(product, channel)
        .ok_or_else(|| anyhow::anyhow!("no free soundboard track"))?;

    let client_cfg = identity::client_config(&product.directory.join("client"))
        .context("loading loopback client identity")?;
    let connect_addr = match product.local_addr {
        std::net::SocketAddr::V4(v4) if v4.ip().is_unspecified() => {
            std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, v4.port()))
        }
        std::net::SocketAddr::V6(v6) if v6.ip().is_unspecified() => {
            std::net::SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, v6.port()))
        }
        other => other,
    };
    let endpoint = transport::NativeTransport::Udp.client(connect_addr, client_cfg)?;
    let conn = endpoint
        .connect(connect_addr, identity::SERVER_NAME)?
        .await
        .context("connecting loopback soundboard publisher")?;

    let role = json!({
        "kind": "audio",
        "track": track,
        "codec": "opus",
        "audio_source": { "kind": "soundboard" }
    });
    let _joined = member_request(&conn, &session, "media", json!({"channel": channel, "role": role}))
        .await
        .context("admitting soundboard track")?;

    let generation = product
        .live
        .lock()
        .unwrap()
        .values()
        .find(|p| p.channel == channel && p.track == Some((track, "audio")))
        .map(|p| p.generation)
        .unwrap_or(0);

    let prod_task = product.clone();
    let clip_name = meta.name.clone();
    let clip_emoji = meta.emoji.clone();
    let chunk_count = meta.chunk_count;

    let handle = tokio::spawn(async move {
        let _ep = endpoint;
        // Brief lead-in so listeners subscribed via push/presence catch the first packet.
        tokio::time::sleep(Duration::from_millis(60)).await;
        let mut rtp_time = 0u32;
        let mut carry = Vec::<u8>::new();
        let mut next_tick = Instant::now();

        'chunks: for chunk_idx in 0..chunk_count {
            if conn.close_reason().is_some() {
                break;
            }
            let chunk = match prod_task
                .with_db(move |db| accounts::load_soundboard_chunk(db, clip_id, chunk_idx))
                .await
            {
                Ok(Some(bytes)) => bytes,
                _ => break,
            };
            carry.extend_from_slice(&chunk);
            let mut cursor = 0usize;
            while cursor + 2 <= carry.len() {
                let len = u16::from_le_bytes([carry[cursor], carry[cursor + 1]]) as usize;
                if len == 0 || len > media::MAX_AUDIO_PAYLOAD {
                    break 'chunks;
                }
                if cursor + 2 + len > carry.len() {
                    break;
                }
                let packet = &carry[cursor + 2..cursor + 2 + len];
                cursor += 2 + len;

                let now = Instant::now();
                if next_tick > now {
                    tokio::time::sleep_until(next_tick).await;
                }
                if conn.close_reason().is_some() {
                    break 'chunks;
                }
                if let Ok(dgram) = media::encode_audio(track, rtp_time, packet) {
                    if conn.send_datagram(dgram).is_err() {
                        break 'chunks;
                    }
                }
                rtp_time = rtp_time.wrapping_add(960); // 20 ms @ 48 kHz
                next_tick += Duration::from_millis(20);
            }
            carry.drain(..cursor);
        }

        // Brief tail so receivers drain jitter buffer cleanly before track closes.
        tokio::time::sleep(Duration::from_millis(120)).await;
        conn.close(0u8.into(), b"soundboard finished");
        let mut map = prod_task.soundboard.active.lock().unwrap();
        if map
            .get(&channel)
            .is_some_and(|a| a.track == track && a.generation == generation)
        {
            map.remove(&channel);
            drop(map);
            prod_task.emit(ServerEvent::Soundboard {
                channel_id: channel,
                clip_id: None,
            });
        }
    });

    {
        let mut map = product.soundboard.active.lock().unwrap();
        map.insert(
            channel,
            ActiveClip {
                clip_id,
                name: clip_name.clone(),
                emoji: clip_emoji.clone(),
                triggered_by: member,
                track,
                generation,
                abort: handle.abort_handle(),
            },
        );
    }

    product.emit(ServerEvent::Soundboard {
        channel_id: channel,
        clip_id: Some(clip_id),
    });

    Ok(json!({
        "playing": true,
        "channel_id": channel,
        "clip_id": clip_id,
        "name": clip_name,
        "emoji": clip_emoji,
        "duration_ms": meta.duration_ms,
        "volume": meta.volume,
        "track": track,
        "generation": generation,
    }))
}
