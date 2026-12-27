//! Consented room stills use the same pinned login and publication as video.
//! No image is handed to WebView content, including the local preview frame.
use super::{Login, PauseGate, Publication, SelectedSource, live};
use anyhow::Result;
use base64::Engine;
use noise_relay::client::{connect_with, publish::member_request};
use noise_relay::share_bridge::StillStamp;
use serde_json::{Value, json};
use std::time::Duration;

type Worker = std::sync::mpsc::Sender<live::Command<SelectedSource>>;

fn allowed(room: &Value, channel: i64, video: Publication) -> bool {
    room["channel"] == channel
        && room["voice_preview"]["version"] == 1
        && room["voice_preview"]["allow_stills"] == true
        && room["tracks"].as_array().is_some_and(|tracks| {
            tracks.iter().any(|t| {
                t["kind"] == "video"
                    && t["track"] == video.track
                    && t["generation"] == video.generation
                    && t["rendition_of"].is_null()
                    && t["paused"] != true
            })
        })
}

fn encode((rgba, (width, height)): live::StillFrame) -> Option<String> {
    let source = image::RgbaImage::from_raw(width, height, rgba)?;
    let rgb = image::DynamicImage::ImageRgba8(source)
        .thumbnail(320, 180)
        .into_rgb8();
    let mut jpeg = Vec::new();
    for quality in [70, 45, 30] {
        jpeg.clear();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, quality)
            .encode_image(&rgb)
            .ok()?;
        if jpeg.len() <= 49_152 {
            return Some(base64::engine::general_purpose::STANDARD.encode(&jpeg));
        }
    }
    None
}

/// One request/response channel per readback. The stamp is taken before
/// the readback and remains attached to it across encoding and submission.
struct Target {
    stamp: StillStamp,
    fields: Value,
}

impl Target {
    fn new(room: &Value, channel: i64, video: Publication, stamp: StillStamp) -> Option<Self> {
        if !allowed(room, channel, video) {
            return None;
        }
        let mut fields =
            json!({"channel":channel, "track":video.track, "generation":video.generation});
        if room["voice_preview"]["source_revisions"] == true {
            fields["source"] = json!(stamp.source);
        } else if stamp.source != 0 {
            // An older server cannot retire a picture under the same track.
            return None;
        }
        Some(Self { stamp, fields })
    }

    fn announcement(&self, announced: u64) -> Option<Value> {
        if self.stamp.source <= announced {
            return None;
        }
        let mut body = self.fields.clone();
        body["op"] = json!("still_source");
        Some(body)
    }

    async fn upload(
        self,
        gate: &PauseGate,
        encoded: impl Future<Output = Result<Option<String>>>,
        send: impl AsyncFnOnce(Value) -> Result<Value>,
    ) -> Result<()> {
        let Some(jpeg) = encoded.await? else {
            return Ok(());
        };
        let mut body = self.fields;
        body["op"] = json!("put_still");
        body["jpeg"] = Value::String(jpeg);
        // Lock only a single poll, including partial writes after stream credit.
        if let Some(result) = gate
            .send_still(self.stamp, async { send(body).await })
            .await
        {
            result?;
        }
        Ok(())
    }
}

async fn publish(
    login: &Login,
    channel: i64,
    video: Publication,
    worker: &Worker,
    gate: &PauseGate,
    stamp: StillStamp,
    announced: &mut u64,
) -> Result<()> {
    let (_endpoint, conn) = connect_with(
        &login.address,
        noise_relay::invite::parse_pin(&login.pin)?,
        login.transport.with_env_override()?,
    )
    .await?;
    let room = member_request(
        &conn,
        &login.session,
        "presence",
        json!({"channel":channel}),
    )
    .await?;
    let Some(target) = Target::new(&room, channel, video, stamp) else {
        return Ok(());
    };
    if let Some(body) = target.announcement(*announced) {
        let Some(result) = gate
            .send_still(
                stamp,
                member_request(&conn, &login.session, "voice_preview", body),
            )
            .await
        else {
            return Ok(());
        };
        result?;
        *announced = stamp.source;
    }
    if gate.still_stamp() != stamp || !gate.allows(stamp.epoch) {
        return Ok(());
    }
    // A one-shot demand causes a fresh readback even with the tile hidden.
    // Never use a frame left over from an earlier grant of consent.
    let (reply, picture) = tokio::sync::oneshot::channel();
    if worker.send(live::Command::Still { stamp, reply }).is_err() {
        return Ok(());
    }
    let frame = picture.await?;
    target
        .upload(
            gate,
            async { Ok(tokio::task::spawn_blocking(move || encode(frame)).await?) },
            async |body| member_request(&conn, &login.session, "voice_preview", body).await,
        )
        .await
}

pub(super) async fn run(
    login: Login,
    channel: i64,
    video: Publication,
    worker: Worker,
    gate: PauseGate,
) {
    let mut announced = 0;
    loop {
        let stamp = gate.still_stamp();
        // A commit wakes a sleeping publisher and drops unfinished work. A
        // blocking encode may finish on its thread, but loses its recipient.
        tokio::select! {
            biased;
            _ = gate.still_changed(stamp) => continue,
            _ = async {
                if gate.allows(stamp.epoch) {
                    let _ = tokio::time::timeout(
                        Duration::from_secs(6),
                        publish(&login, channel, video, &worker, &gate, stamp, &mut announced),
                    ).await;
                }
                tokio::time::sleep(Duration::from_secs(20)).await;
            } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_consented_live_root_at_this_generation_can_request_a_picture() {
        let video = Publication {
            track: 9,
            generation: 26,
        };
        let room = json!({"channel":7, "tracks":[{"kind":"video","track":9,"generation":26}],
            "voice_preview":{"version":1,"allow_stills":true}});
        assert!(allowed(&room, 7, video));
        assert!(!allowed(&room, 8, video));
        assert!(!allowed(&room, 7, Publication { track: 8, ..video }));
        for (path, value) in [
            ("/tracks/0/generation", json!(25)),
            ("/tracks/0/kind", json!("audio")),
            ("/voice_preview/allow_stills", json!(false)),
            ("/voice_preview", Value::Null),
        ] {
            let mut denied = room.clone();
            *denied.pointer_mut(path).unwrap() = value;
            assert!(!allowed(&denied, 7, video));
        }
        for field in ["rendition_of", "paused"] {
            let mut denied = room.clone();
            denied["tracks"][0][field] = json!(true);
            assert!(!allowed(&denied, 7, video));
        }
    }

    fn target(gate: &PauseGate, capable: bool) -> Option<Target> {
        let video = Publication {
            track: 9,
            generation: 26,
        };
        let mut room = json!({"channel":7, "tracks":[{"kind":"video","track":9,"generation":26}],
            "voice_preview":{"version":1,"allow_stills":true}});
        if capable {
            room["voice_preview"]["source_revisions"] = json!(true);
        }
        Target::new(&room, 7, video, gate.still_stamp())
    }

    #[tokio::test]
    async fn old_server_gets_original_wire_shape_and_no_pictures_after_switch() {
        let gate = PauseGate::default();
        let original = target(&gate, false).unwrap();
        assert!(original.announcement(0).is_none());
        original
            .upload(&gate, async { Ok(Some("old".into())) }, async |body| {
                assert_eq!(
                    body,
                    json!({"op":"put_still","channel":7,"track":9,"generation":26,"jpeg":"old"})
                );
                Ok(json!({}))
            })
            .await
            .unwrap();
        gate.advance_still_source();
        assert!(target(&gate, false).is_none());
        let next = target(&gate, true).unwrap();
        assert_eq!(
            next.announcement(0).unwrap(),
            json!({"op":"still_source","channel":7,"track":9,"generation":26,"source":1})
        );
        assert!(next.announcement(1).is_none());
        let mut submitted = false;
        next.upload(&gate, async { Ok(Some("new".into())) }, async |body| {
            submitted = true;
            assert_eq!(body["source"], 1);
            assert_eq!(body["op"], "put_still");
            Ok(json!({}))
        })
        .await
        .unwrap();
        assert!(submitted);
    }

    #[tokio::test]
    async fn held_encoder_result_cannot_start_an_upload_after_a_live_switch() {
        let gate = PauseGate::default();
        let first = gate.epoch();
        let (finish, held) = tokio::sync::oneshot::channel();
        let job = target(&gate, true).unwrap().upload(
            &gate,
            async { Ok(Some(held.await?)) },
            async |_| panic!("retired JPEG was submitted"),
        );
        tokio::pin!(job);
        tokio::select! {
            biased;
            _ = &mut job => panic!("encode should still be held"),
            _ = std::future::ready(()) => {}
        }
        gate.advance_still_source();
        assert!(gate.allows(first));
        finish.send("old".into()).unwrap();
        job.await.unwrap();
    }

    #[tokio::test]
    async fn switching_drops_an_upload_blocked_on_stream_credit() {
        let gate = PauseGate::default();
        let first = gate.still_stamp();
        let (credit, waiting) = tokio::sync::oneshot::channel::<()>();
        let upload = gate.send_still(first, async {
            let _ = waiting.await;
            panic!("retired request reached another submit");
        });
        tokio::pin!(upload);
        tokio::select! {
            biased;
            _ = &mut upload => panic!("missing back pressure"),
            _ = std::future::ready(()) => {}
        }
        gate.advance_still_source();
        assert!(gate.allows(first.epoch));
        gate.still_changed(first).await;
        assert!(upload.await.is_none());
        assert!(credit.send(()).is_err());
    }

    #[tokio::test]
    async fn still_is_bounded_and_cannot_cross_a_pause_even_after_resume() {
        let gate = PauseGate::default();
        let stamp = gate.still_stamp();
        let rgba = (0..960 * 540 * 4).map(|i| (i * 13) as u8).collect();
        let text = encode((rgba, (960, 540))).unwrap();
        let jpeg = base64::engine::general_purpose::STANDARD
            .decode(text)
            .unwrap();
        assert!(jpeg.len() <= 49_152);
        let image = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((image.width(), image.height()), (320, 180));
        assert!(gate.request(1, true) && gate.request(2, false) && gate.resume(2));
        assert!(
            gate.send_still(stamp, async { panic!("submitted retired still") })
                .await
                .is_none()
        );
    }
}
