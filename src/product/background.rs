//! Classify application data before Quinn encrypts it for UDP or the TCP carrier.
use crate::history::{self, Command};
use serde::Deserialize;
use std::borrow::Cow;

// Control uses Quinn's default 0, video keyframes -1, and dependent pictures -2.
pub(super) const PRIORITY: i32 = -3;
pub(super) const LIVE_CHUNK: usize = 8 * 1024;

pub(super) fn bulk(command: &Command) -> bool {
    matches!(
        command,
        Command::Sync { .. } | Command::UploadChunk { .. } | Command::DownloadChunk { .. }
    )
}

pub(super) fn wire_bulk(bytes: &[u8]) -> bool {
    // Borrow only the operation names. In particular, avoid copying an
    // upload's base64 body merely to classify its outbound stream.
    #[derive(Deserialize)]
    struct Envelope<'a> {
        #[serde(borrow)]
        request: Request<'a>,
    }
    #[derive(Deserialize)]
    struct Request<'a> {
        #[serde(borrow)]
        area: Cow<'a, str>,
        #[serde(borrow)]
        command: Operation<'a>,
    }
    #[derive(Deserialize)]
    struct Operation<'a> {
        #[serde(borrow)]
        op: Cow<'a, str>,
    }
    serde_json::from_slice::<Envelope>(bytes).is_ok_and(|msg| {
        msg.request.area == "history"
            && matches!(
                msg.request.command.op.as_ref(),
                "sync" | "upload_chunk" | "download_chunk"
            )
    })
}

pub(super) fn limit_response(command: &mut Command) {
    match command {
        Command::DownloadChunk { max_bytes, .. }
            if max_bytes.unwrap_or_default() <= history::MAX_CHUNK_BYTES =>
        {
            *max_bytes = Some(
                max_bytes
                    .unwrap_or(history::MAX_CHUNK_BYTES)
                    .min(LIVE_CHUNK),
            );
        }
        Command::Sync { limit, .. } if limit.unwrap_or_default() <= history::MAX_SYNC_LIMIT => {
            *limit = Some(limit.unwrap_or(history::DEFAULT_SYNC_LIMIT).min(8));
        }
        // Keep invalid values intact for the normal authorization and validation path.
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn both_directions_classify_chunks_and_sync_below_media() {
        for (command, background) in [
            (json!({"op":"sync","channel_id":1}), true),
            (
                json!({"op":"upload_chunk","channel_id":1,"upload_id":"a","offset":0,"data_b64":"AA=="}),
                true,
            ),
            (
                json!({"op":"download_chunk","channel_id":1,"attachment_id":"a"}),
                true,
            ),
            (
                json!({"op":"get_receipt","channel_id":1,"client_message_id":"b"}),
                false,
            ),
            (
                json!({"op":"send_message","channel_id":1,"client_message_id":"b","body":"sync"}),
                false,
            ),
        ] {
            let cmd: Command = serde_json::from_value(command.clone()).unwrap();
            assert_eq!(bulk(&cmd), background);
            let wire = serde_json::to_vec(&json!({"request":{"area":"history","command":command}}))
                .unwrap();
            assert_eq!(wire_bulk(&wire), background);
        }
        assert!(!wire_bulk(b"PING"));
    }
}
