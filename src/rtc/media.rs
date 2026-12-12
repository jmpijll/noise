//! Native encoded media contract ("NR media v1") shared by native clients and
//! the browser gateway. Byte 0 is always the relay track, as the relay requires.
//!
//! - Audio, one QUIC datagram per Opus packet (`Role::Publish`):
//!   `[track u8][0x10 Opus 48 kHz][rtp_time u32 BE, 48 kHz][Opus packet]`, at most
//!   [`crate::relay::MAX_PACKET`] bytes in total.
//! - Video, one uni-stream per frame via [`crate::frame::send_video`] (`Role::PublishVideo`):
//!   `[track u8][0x11 VP8][flags u8, bit 0 keyframe][sequence u8][rtp_time u32 BE, 90 kHz][VP8 frame]`,
//!   at most [`crate::frame::MAX_FRAME`] bytes in total. `sequence` counts frames
//!   modulo 256 per publisher; a receiver that sees a gap must not decode deltas
//!   until the next key frame and should request one.
//!
//! The codec bytes differ from the AV1 probe envelope (byte 1 = 1) so a receiver
//! can never mistake one for the other.
use anyhow::{Result, bail, ensure};
use bytes::{BufMut, Bytes, BytesMut};

use super::Kind;
use crate::{frame::MAX_FRAME, relay::MAX_PACKET};

pub const OPUS: u8 = 0x10;
pub const VP8: u8 = 0x11;
/// AV1 temporal unit (OBU stream, as in IVF), same layout as VP8.
pub const AV1: u8 = 0x12;
/// H.264 Annex-B access unit.
pub const H264: u8 = 0x13;
/// H.265 / HEVC Annex-B access unit.
pub const H265: u8 = 0x14;
/// VP9 frame.
pub const VP9: u8 = 0x15;
pub const AUDIO_HEADER: usize = 6;
pub const VIDEO_HEADER: usize = 8;
pub const FLAG_KEYFRAME: u8 = 1;
pub const MAX_AUDIO_PAYLOAD: usize = MAX_PACKET - AUDIO_HEADER;
pub const MAX_VIDEO_PAYLOAD: usize = MAX_FRAME - VIDEO_HEADER;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Codec {
    Opus,
    Vp8,
    Av1,
    H264,
    #[serde(alias = "hevc")]
    H265,
    Vp9,
}

impl Codec {
    /// The name used in JSON, e.g. a native media join's `codec`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Opus => "opus",
            Self::Vp8 => "vp8",
            Self::Av1 => "av1",
            Self::H264 => "h264",
            Self::H265 => "h265",
            Self::Vp9 => "vp9",
        }
    }
}

/// One decoded encoded-media unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Media {
    pub track: u8,
    pub kind: Kind,
    pub codec: Codec,
    pub keyframe: bool,
    /// Video frame counter modulo 256; 0 for audio.
    pub sequence: u8,
    /// RTP media time: 48 kHz for audio, 90 kHz for video.
    pub rtp_time: u32,
    pub payload: Bytes,
}

pub fn encode_audio(track: u8, rtp_time: u32, opus: &[u8]) -> Result<Bytes> {
    ensure!(
        (1..=MAX_AUDIO_PAYLOAD).contains(&opus.len()),
        "invalid audio payload length"
    );
    let mut out = BytesMut::with_capacity(AUDIO_HEADER + opus.len());
    out.put_u8(track);
    out.put_u8(OPUS);
    out.put_u32(rtp_time);
    out.extend_from_slice(opus);
    Ok(out.freeze())
}

pub fn encode_video(
    track: u8,
    sequence: u8,
    rtp_time: u32,
    keyframe: bool,
    vp8: &[u8],
) -> Result<Bytes> {
    encode_frame(VP8, track, sequence, rtp_time, keyframe, vp8)
}

pub fn encode_av1(
    track: u8,
    sequence: u8,
    rtp_time: u32,
    keyframe: bool,
    av1: &[u8],
) -> Result<Bytes> {
    encode_frame(AV1, track, sequence, rtp_time, keyframe, av1)
}

pub fn encode_video_codec(
    codec: Codec,
    track: u8,
    sequence: u8,
    rtp_time: u32,
    keyframe: bool,
    frame: &[u8],
) -> Result<Bytes> {
    let tag = match codec {
        Codec::Vp8 => VP8,
        Codec::Av1 => AV1,
        Codec::H264 => H264,
        Codec::H265 => H265,
        Codec::Vp9 => VP9,
        Codec::Opus => bail!("opus is not a video codec"),
    };
    encode_frame(tag, track, sequence, rtp_time, keyframe, frame)
}

fn encode_frame(
    codec: u8,
    track: u8,
    sequence: u8,
    rtp_time: u32,
    keyframe: bool,
    frame: &[u8],
) -> Result<Bytes> {
    ensure!(
        (1..=MAX_VIDEO_PAYLOAD).contains(&frame.len()),
        "invalid video payload length"
    );
    let mut out = BytesMut::with_capacity(VIDEO_HEADER + frame.len());
    out.put_u8(track);
    out.put_u8(codec);
    out.put_u8(if keyframe { FLAG_KEYFRAME } else { 0 });
    out.put_u8(sequence);
    out.put_u32(rtp_time);
    out.extend_from_slice(frame);
    Ok(out.freeze())
}

/// Parse one unit. Unknown codecs, flags or empty payloads are rejected.
#[allow(clippy::needless_pass_by_value)] // Public API signature kept stable.
pub fn decode(raw: Bytes) -> Result<Media> {
    match raw.get(1) {
        Some(&OPUS) => {
            ensure!(
                raw.len() > AUDIO_HEADER && raw.len() <= MAX_PACKET,
                "invalid audio length"
            );
            Ok(Media {
                track: raw[0],
                kind: Kind::Audio,
                codec: Codec::Opus,
                keyframe: false,
                sequence: 0,
                rtp_time: u32::from_be_bytes(raw[2..6].try_into()?),
                payload: raw.slice(AUDIO_HEADER..),
            })
        }
        Some(&codec) if matches!(codec, VP8 | AV1 | H264 | H265 | VP9) => {
            ensure!(
                raw.len() > VIDEO_HEADER && raw.len() <= MAX_FRAME,
                "invalid video length"
            );
            ensure!(raw[2] & !FLAG_KEYFRAME == 0, "invalid flags");
            let decoded_codec = match codec {
                VP8 => Codec::Vp8,
                AV1 => Codec::Av1,
                H264 => Codec::H264,
                H265 => Codec::H265,
                VP9 => Codec::Vp9,
                _ => unreachable!(),
            };
            Ok(Media {
                track: raw[0],
                kind: Kind::Video,
                codec: decoded_codec,
                keyframe: raw[2] & FLAG_KEYFRAME != 0,
                sequence: raw[3],
                rtp_time: u32::from_be_bytes(raw[4..8].try_into()?),
                payload: raw.slice(VIDEO_HEADER..),
            })
        }
        _ => bail!("unknown media codec"),
    }
}

/// A VP8 frame starts with a frame tag whose lowest bit is 0 for key frames.
pub fn vp8_is_keyframe(frame: &[u8]) -> bool {
    frame.first().is_some_and(|b| b & 1 == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_rejects() {
        let a = encode_audio(1, 960, &[0xf8, 0xff, 0xfe]).unwrap();
        assert_eq!(&a[..6], &[1, OPUS, 0, 0, 3, 0xc0]);
        let m = decode(a).unwrap();
        assert_eq!((m.track, m.kind, m.rtp_time), (1, Kind::Audio, 960));
        assert_eq!(&m.payload[..], &[0xf8, 0xff, 0xfe]);

        let v = encode_video(3, 7, 9000, true, &[0x10, 2, 3]).unwrap();
        let m = decode(v).unwrap();
        assert!(m.keyframe && m.kind == Kind::Video && m.rtp_time == 9000 && m.sequence == 7);
        assert_eq!(m.codec, Codec::Vp8);
        let m = decode(encode_av1(3, 8, 9000, false, &[0x12, 0]).unwrap()).unwrap();
        assert_eq!((m.codec, m.sequence, m.keyframe), (Codec::Av1, 8, false));
        for (codec, seq, kf) in [
            (Codec::H264, 9, true),
            (Codec::H265, 10, true),
            (Codec::Vp9, 11, false),
        ] {
            let m = decode(encode_video_codec(codec, 3, seq, 9000, kf, &[0, 0, 0, 1, 0x65]).unwrap()).unwrap();
            assert_eq!((m.codec, m.sequence, m.keyframe), (codec, seq, kf));
        }

        assert!(encode_audio(1, 0, &[0; MAX_AUDIO_PAYLOAD + 1]).is_err());
        assert!(encode_audio(1, 0, &[]).is_err());
        assert!(decode(Bytes::from_static(&[1, OPUS, 0, 0, 0, 0])).is_err());
        assert!(decode(Bytes::from_static(&[1, 1, 0, 0, 0, 0, 0, 0, 9])).is_err());
        assert!(decode(Bytes::from_static(&[1, VP8, 2, 0, 0, 0, 0, 0, 9])).is_err());
        assert!(vp8_is_keyframe(&[0x10]) && !vp8_is_keyframe(&[0x11]));
    }
}
