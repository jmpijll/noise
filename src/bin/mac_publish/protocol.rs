//! Stdin/stdout wire protocol for `noise-mac-publish`.
//!
//! Stdin begins with one bounded UTF-8 JSON configuration line terminated by
//! `\n`, immediately followed by binary framed packets:
//! `[type: u8][length: u32 BE][payload: length bytes]`.
//! Stdout carries flushed single-line JSON events.

use std::io::{BufRead, Read, Write};

use anyhow::{Context, Result, bail, ensure};
use bytes::{Bytes, BytesMut};
use noise_relay::{
    client::{
        Login,
        publish::{VideoColor, VideoFormat},
    },
    invite,
    rtc::media::{Codec, FLAG_KEYFRAME, MAX_VIDEO_PAYLOAD},
    transport::NativeTransport,
};
use serde::Deserialize;
use serde_json::{Value, json};

pub const MAX_CONFIG_LINE: usize = 8192;
pub const VIDEO_FRAME_HEADER: usize = 5;
pub const MAX_VIDEO_FRAME_PAYLOAD: usize = VIDEO_FRAME_HEADER + MAX_VIDEO_PAYLOAD;
/// Up to 1 second of 48 kHz stereo interleaved Float32 LE PCM per packet.
pub const MAX_AUDIO_PCM_PAYLOAD: usize = 48_000 * 2 * 4;
pub const MIN_KBPS: u32 = 1;
pub const MAX_KBPS: u32 = 1_000_000;

pub const PKT_VIDEO_FRAME: u8 = 0x01;
pub const PKT_AUDIO_PCM: u8 = 0x02;
pub const PKT_PAUSE: u8 = 0x03;
pub const PKT_RESUME: u8 = 0x04;
pub const PKT_VIDEO_FORMAT: u8 = 0x05;
pub const PKT_RATE_CONFIG: u8 = 0x06;
pub const PKT_AUDIO_CONFIG: u8 = 0x07;
pub const PKT_STOP: u8 = 0x08;

fn default_requested_kbps() -> u32 {
    6_000
}

fn default_codec() -> String {
    "h264".to_owned()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StartupConfig {
    #[serde(alias = "address")]
    pub host: String,
    pub pin: String,
    pub session: String,
    pub channel: i64,
    pub track: u8,
    #[serde(default)]
    pub audio_track: Option<u8>,
    #[serde(default)]
    pub audio_lane: bool,
    #[serde(default)]
    pub audio_enabled: bool,
    pub width: u16,
    pub height: u16,
    pub fps: u16,
    #[serde(default = "default_requested_kbps")]
    pub requested_kbps: u32,
    #[serde(default)]
    pub manual: bool,
    #[serde(default = "default_codec")]
    pub codec: String,
    #[serde(default)]
    pub transport: NativeTransport,
    #[serde(default)]
    pub paused: bool,
}

#[derive(Clone)]
pub struct ValidatedConfig {
    pub login: Login,
    pub channel: i64,
    pub track: u8,
    pub audio_track: Option<u8>,
    pub audio_lane: Option<u8>,
    pub audio_enabled: bool,
    pub format: VideoFormat,
    pub requested_kbps: u32,
    pub manual: bool,
    pub codec: Codec,
    pub paused: bool,
}

impl ValidatedConfig {
    pub fn secrets(&self) -> [&str; 2] {
        [self.login.pin.as_str(), self.login.session.as_str()]
    }
}

impl StartupConfig {
    pub fn parse_and_validate(line: &[u8]) -> Result<ValidatedConfig> {
        let cfg: Self = serde_json::from_slice(line)
            .map_err(|_| anyhow::anyhow!("invalid startup config JSON"))?;
        cfg.validate()
    }

    pub fn validate(self) -> Result<ValidatedConfig> {
        ensure!(
            !self.host.is_empty() && invite::valid_address(&self.host),
            "invalid relay host address"
        );
        invite::parse_pin(&self.pin).map_err(|_| anyhow::anyhow!("invalid server pin"))?;
        ensure!(
            !self.session.is_empty()
                && !self
                    .session
                    .bytes()
                    .any(|b| b.is_ascii_control() || b.is_ascii_whitespace()),
            "invalid session token"
        );
        ensure!(self.channel > 0, "channel must be positive");
        let format = VideoFormat {
            width: self.width,
            height: self.height,
            fps: self.fps,
            color: VideoColor::Sdr,
        };
        validate_format(format)?;
        ensure!(
            (MIN_KBPS..=MAX_KBPS).contains(&self.requested_kbps),
            "requestedKbps out of range"
        );
        let codec = match self.codec.as_str() {
            "h264" => Codec::H264,
            "h265" | "hevc" => Codec::H265,
            _ => bail!("unsupported video codec (expected h264 or h265)"),
        };
        if let Some(audio_track) = self.audio_track {
            ensure!(
                audio_track != self.track,
                "audioTrack must differ from video track"
            );
        }
        ensure!(
            !self.audio_lane || self.audio_track.is_some(),
            "audioLane requires audioTrack"
        );
        ensure!(
            !self.audio_enabled || self.audio_track.is_some(),
            "audioEnabled requires audioTrack"
        );
        let login = Login {
            address: self.host,
            pin: self.pin,
            invite_hash: String::new(),
            session: self.session,
            transport: self.transport,
        };
        Ok(ValidatedConfig {
            login,
            channel: self.channel,
            track: self.track,
            audio_track: self.audio_track,
            audio_lane: self.audio_lane.then_some(self.audio_track).flatten(),
            audio_enabled: self.audio_enabled,
            format,
            requested_kbps: self.requested_kbps,
            manual: self.manual,
            codec,
            paused: self.paused,
        })
    }
}

pub fn validate_format(format: VideoFormat) -> Result<()> {
    ensure!(
        (2..=3840).contains(&format.width)
            && (2..=2160).contains(&format.height)
            && (1..=120).contains(&format.fps),
        "invalid video format dimensions or fps"
    );
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub struct VideoFramePacket {
    pub source: u64,
    pub keyframe: bool,
    pub rtp_time: u32,
    pub payload: Bytes,
}

#[derive(PartialEq, Eq)]
pub enum Packet {
    VideoFrame(VideoFramePacket),
    AudioPcm(u64, Vec<u8>),
    Pause,
    Resume,
    VideoFormat(VideoFormat),
    RateConfig { requested_kbps: u32, manual: bool },
    AudioConfig { enabled: bool },
    Stop,
}

impl std::fmt::Debug for Packet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::VideoFrame(v) => f.debug_tuple("VideoFrame").field(v).finish(),
            Self::AudioPcm(_, b) => f.debug_struct("AudioPcm").field("bytes", &b.len()).finish(),
            Self::Pause => f.write_str("Pause"),
            Self::Resume => f.write_str("Resume"),
            Self::VideoFormat(v) => f
                .debug_struct("VideoFormat")
                .field("width", &v.width)
                .field("height", &v.height)
                .field("fps", &v.fps)
                .finish(),
            Self::RateConfig {
                requested_kbps,
                manual,
            } => f
                .debug_struct("RateConfig")
                .field("requested_kbps", requested_kbps)
                .field("manual", manual)
                .finish(),
            Self::AudioConfig { enabled } => f
                .debug_struct("AudioConfig")
                .field("enabled", enabled)
                .finish(),
            Self::Stop => f.write_str("Stop"),
        }
    }
}

/// Read one bounded UTF-8 config line ending in `\n` without reading past it.
pub fn read_config_line<R: BufRead>(reader: &mut R) -> Result<Vec<u8>> {
    let mut line = Vec::with_capacity(512);
    let read = reader
        .take((MAX_CONFIG_LINE + 1) as u64)
        .read_until(b'\n', &mut line)
        .context("reading startup config line")?;
    ensure!(read > 0, "stdin closed before startup config");
    ensure!(
        line.len() <= MAX_CONFIG_LINE && line.ends_with(b"\n"),
        "startup config line exceeds limit or is missing newline"
    );
    line.pop(); // '\n'
    if line.ends_with(b"\r") {
        line.pop();
    }
    if line.starts_with(b"\xef\xbb\xbf") {
        line.drain(..3);
    }
    Ok(line)
}

/// Read the next framed binary packet from `reader`.
///
/// Returns `Ok(None)` on a clean EOF right at a packet boundary. Truncated
/// headers/payloads or invalid fields return an error.
pub fn read_packet<R: Read>(reader: &mut R) -> Result<Option<Packet>> {
    let mut header = [0u8; 5];
    match read_first_byte(reader)? {
        None => return Ok(None),
        Some(first) => header[0] = first,
    }
    reader
        .read_exact(&mut header[1..])
        .map_err(|_| anyhow::anyhow!("truncated packet header"))?;
    let kind = header[0];
    let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;

    let (source, len) = if matches!(kind, PKT_VIDEO_FRAME | PKT_AUDIO_PCM) {
        ensure!(len >= 8, "missing media source generation");
        let mut source = [0; 8];
        reader
            .read_exact(&mut source)
            .context("truncated source generation")?;
        (u64::from_be_bytes(source), len - 8)
    } else {
        (0, len)
    };

    match kind {
        PKT_VIDEO_FRAME => {
            ensure!(
                (VIDEO_FRAME_HEADER + 1..=MAX_VIDEO_FRAME_PAYLOAD).contains(&len),
                "invalid VIDEO_FRAME length: {len}"
            );
            let mut frame_hdr = [0u8; VIDEO_FRAME_HEADER];
            reader
                .read_exact(&mut frame_hdr)
                .map_err(|_| anyhow::anyhow!("truncated VIDEO_FRAME header"))?;
            let flags = frame_hdr[0];
            ensure!(
                flags & !FLAG_KEYFRAME == 0,
                "invalid VIDEO_FRAME flags: 0x{flags:02x}"
            );
            let rtp_time =
                u32::from_be_bytes([frame_hdr[1], frame_hdr[2], frame_hdr[3], frame_hdr[4]]);
            let data_len = len - VIDEO_FRAME_HEADER;
            let mut buf = BytesMut::zeroed(data_len);
            reader
                .read_exact(&mut buf)
                .map_err(|_| anyhow::anyhow!("truncated VIDEO_FRAME payload"))?;
            Ok(Some(Packet::VideoFrame(VideoFramePacket {
                source,
                keyframe: flags & FLAG_KEYFRAME != 0,
                rtp_time,
                payload: buf.freeze(),
            })))
        }
        PKT_AUDIO_PCM => {
            ensure!(
                len <= MAX_AUDIO_PCM_PAYLOAD && len.is_multiple_of(8),
                "invalid AUDIO_PCM length: {len}"
            );
            let mut buf = vec![0u8; len];
            if len > 0 {
                reader
                    .read_exact(&mut buf)
                    .map_err(|_| anyhow::anyhow!("truncated AUDIO_PCM payload"))?;
            }
            Ok(Some(Packet::AudioPcm(source, buf)))
        }
        PKT_PAUSE => {
            ensure!(len == 0, "PAUSE packet must have zero length");
            Ok(Some(Packet::Pause))
        }
        PKT_RESUME => {
            ensure!(len == 0, "RESUME packet must have zero length");
            Ok(Some(Packet::Resume))
        }
        PKT_VIDEO_FORMAT => {
            ensure!(len == 6, "VIDEO_FORMAT packet must be 6 bytes");
            let mut buf = [0u8; 6];
            reader
                .read_exact(&mut buf)
                .map_err(|_| anyhow::anyhow!("truncated VIDEO_FORMAT payload"))?;
            let format = VideoFormat {
                width: u16::from_be_bytes([buf[0], buf[1]]),
                height: u16::from_be_bytes([buf[2], buf[3]]),
                fps: u16::from_be_bytes([buf[4], buf[5]]),
                color: VideoColor::Sdr,
            };
            validate_format(format)?;
            Ok(Some(Packet::VideoFormat(format)))
        }
        PKT_RATE_CONFIG => {
            ensure!(len == 5, "RATE_CONFIG packet must be 5 bytes");
            let mut buf = [0u8; 5];
            reader
                .read_exact(&mut buf)
                .map_err(|_| anyhow::anyhow!("truncated RATE_CONFIG payload"))?;
            let requested_kbps = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
            let manual = buf[4];
            ensure!(
                (MIN_KBPS..=MAX_KBPS).contains(&requested_kbps),
                "RATE_CONFIG requestedKbps out of range"
            );
            ensure!(manual <= 1, "RATE_CONFIG manual flag must be 0 or 1");
            Ok(Some(Packet::RateConfig {
                requested_kbps,
                manual: manual == 1,
            }))
        }
        PKT_AUDIO_CONFIG => {
            ensure!(len == 1, "AUDIO_CONFIG packet must be 1 byte");
            let mut buf = [0u8; 1];
            reader
                .read_exact(&mut buf)
                .map_err(|_| anyhow::anyhow!("truncated AUDIO_CONFIG payload"))?;
            ensure!(buf[0] <= 1, "AUDIO_CONFIG enabled flag must be 0 or 1");
            Ok(Some(Packet::AudioConfig {
                enabled: buf[0] == 1,
            }))
        }
        PKT_STOP => {
            ensure!(len == 0, "STOP packet must have zero length");
            Ok(Some(Packet::Stop))
        }
        other => bail!("unknown packet type 0x{other:02x}"),
    }
}

fn read_first_byte<R: Read>(reader: &mut R) -> Result<Option<u8>> {
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) => return Ok(None),
            Ok(_) => return Ok(Some(byte[0])),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err).context("reading packet header"),
        }
    }
}

/// Remove any secret material (`pin`, `session`) from an error message before
/// writing to stdout or stderr.
pub fn redact_secrets(text: &str, secrets: &[&str]) -> String {
    let mut out = text.to_owned();
    for secret in secrets {
        if !secret.is_empty() && out.contains(secret) {
            out = out.replace(secret, "[redacted]");
        }
    }
    out
}

/// Emit one single-line JSON event to stdout and flush immediately.
pub fn emit_stdout(event: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = serde_json::to_writer(&mut out, event);
    let _ = out.write_all(b"\n");
    let _ = out.flush();
}

pub fn keyframe_event(reason: &str) -> Value {
    json!({
        "event": "keyframe",
        "reason": reason,
    })
}

pub fn error_event(scope: &str, message: &str, fatal: bool, secrets: &[&str]) -> Value {
    let safe = redact_secrets(message, secrets);
    json!({
        "event": "error",
        "scope": scope,
        "message": safe,
        "fatal": fatal,
    })
}

pub fn ended_event(
    reason: &str,
    frames_sent: u64,
    keyframes_sent: u64,
    frames_dropped: u64,
    audio_packets_sent: u64,
    audio_dropped: u64,
) -> Value {
    json!({
        "event": "ended",
        "reason": reason,
        "framesSent": frames_sent,
        "keyframesSent": keyframes_sent,
        "framesDropped": frames_dropped,
        "audioPacketsSent": audio_packets_sent,
        "audioDropped": audio_dropped,
    })
}

#[cfg(test)]
pub fn encode_packet_frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let media = matches!(kind, PKT_VIDEO_FRAME | PKT_AUDIO_PCM);
    let len = payload.len() + if media { 8 } else { 0 };
    let mut out = Vec::with_capacity(5 + len);
    out.push(kind);
    out.extend_from_slice(&(len as u32).to_be_bytes());
    if media {
        out.extend_from_slice(&0u64.to_be_bytes());
    }
    out.extend_from_slice(payload);
    out
}

#[cfg(test)]
pub fn encode_video_frame(keyframe: bool, rtp_time: u32, annex_b: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(5 + annex_b.len());
    payload.push(u8::from(keyframe));
    payload.extend_from_slice(&rtp_time.to_be_bytes());
    payload.extend_from_slice(annex_b);
    encode_packet_frame(PKT_VIDEO_FRAME, &payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn sample_pin() -> String {
        "a".repeat(64)
    }

    fn sample_config_json() -> Value {
        json!({
            "host": "127.0.0.1:47990",
            "pin": sample_pin(),
            "session": "secret-session-token-1234",
            "channel": 7,
            "track": 1,
            "audioTrack": 2,
            "audioLane": true,
            "audioEnabled": false,
            "width": 1920,
            "height": 1080,
            "fps": 60,
            "requestedKbps": 8000,
            "manual": false,
            "codec": "h264",
            "transport": "udp",
            "paused": false
        })
    }

    #[test]
    fn config_line_stops_at_newline_preserving_following_binary_packets() {
        let mut wire = serde_json::to_vec(&sample_config_json()).unwrap();
        wire.push(b'\n');
        wire.extend_from_slice(&encode_video_frame(true, 90_000, &[0, 0, 0, 1, 0x65]));
        wire.extend_from_slice(&encode_packet_frame(PKT_PAUSE, &[]));
        wire.extend_from_slice(&encode_packet_frame(PKT_STOP, &[]));

        let mut reader = std::io::BufReader::new(Cursor::new(wire));
        let line = read_config_line(&mut reader).unwrap();
        let cfg = StartupConfig::parse_and_validate(&line).unwrap();
        assert_eq!(cfg.channel, 7);
        assert_eq!(cfg.track, 1);
        assert_eq!(cfg.audio_track, Some(2));
        assert_eq!(cfg.audio_lane, Some(2));
        assert_eq!(cfg.codec, Codec::H264);

        let p1 = read_packet(&mut reader).unwrap().unwrap();
        assert_eq!(
            p1,
            Packet::VideoFrame(VideoFramePacket {
                source: 0,
                keyframe: true,
                rtp_time: 90_000,
                payload: Bytes::from_static(&[0, 0, 0, 1, 0x65]),
            })
        );
        assert_eq!(read_packet(&mut reader).unwrap(), Some(Packet::Pause));
        assert_eq!(read_packet(&mut reader).unwrap(), Some(Packet::Stop));
        assert_eq!(read_packet(&mut reader).unwrap(), None);
    }

    #[test]
    fn validates_h264_and_hevc_codecs_and_rejects_av1_encode() {
        let mut omitted = sample_config_json();
        omitted.as_object_mut().unwrap().remove("codec");
        let cfg = StartupConfig::parse_and_validate(&serde_json::to_vec(&omitted).unwrap()).unwrap();
        assert_eq!(cfg.codec, Codec::H264);
        assert!(cfg.format.color == VideoColor::Sdr);

        for (raw, expected) in [
            ("h264", Codec::H264),
            ("h265", Codec::H265),
            ("hevc", Codec::H265),
        ] {
            let mut val = sample_config_json();
            val["codec"] = json!(raw);
            let cfg =
                StartupConfig::parse_and_validate(&serde_json::to_vec(&val).unwrap()).unwrap();
            assert_eq!(cfg.codec, expected, "codec {raw}");
            assert!(cfg.format.color == VideoColor::Sdr);
        }

        for rejected in ["av1", "AV1", "H265", "vp8", "vp9", "opus", ""] {
            let mut val = sample_config_json();
            val["codec"] = json!(rejected);
            let err = StartupConfig::parse_and_validate(&serde_json::to_vec(&val).unwrap())
                .err()
                .unwrap_or_else(|| panic!("codec {rejected:?} should be rejected"))
                .to_string();
            assert!(err.contains("unsupported video codec"), "{rejected}: {err}");
        }
    }

    #[test]
    fn rejects_invalid_configs_and_never_leaks_secrets() {
        let mut bad = sample_config_json();
        bad["pin"] = json!("not-a-valid-pin-secret");
        let err = StartupConfig::parse_and_validate(&serde_json::to_vec(&bad).unwrap())
            .err()
            .unwrap()
            .to_string();
        assert!(!err.contains("not-a-valid-pin-secret"));

        let mut same_track = sample_config_json();
        same_track["audioTrack"] = json!(1);
        assert!(StartupConfig::parse_and_validate(&serde_json::to_vec(&same_track).unwrap()).is_err());

        let mut lane_without_track = sample_config_json();
        lane_without_track["audioTrack"] = Value::Null;
        lane_without_track["audioLane"] = json!(true);
        assert!(
            StartupConfig::parse_and_validate(&serde_json::to_vec(&lane_without_track).unwrap())
                .is_err()
        );

        let mut enabled_without_track = sample_config_json();
        enabled_without_track["audioTrack"] = Value::Null;
        enabled_without_track["audioLane"] = json!(false);
        enabled_without_track["audioEnabled"] = json!(true);
        assert!(
            StartupConfig::parse_and_validate(&serde_json::to_vec(&enabled_without_track).unwrap())
                .is_err()
        );

        let mut oversized = vec![b' '; MAX_CONFIG_LINE + 1];
        oversized.push(b'\n');
        let mut r = std::io::BufReader::new(Cursor::new(oversized));
        assert!(read_config_line(&mut r).is_err());
    }

    #[test]
    fn parses_all_control_and_media_packets_and_rejects_malformed_ones() {
        let mut wire = Vec::new();
        // Audio PCM: 2 stereo frames = 16 bytes
        wire.extend_from_slice(&encode_packet_frame(PKT_AUDIO_PCM, &[0u8; 16]));
        // Pause & Resume
        wire.extend_from_slice(&encode_packet_frame(PKT_PAUSE, &[]));
        wire.extend_from_slice(&encode_packet_frame(PKT_RESUME, &[]));
        // Video format 1280x720@30
        let mut fmt = Vec::new();
        fmt.extend_from_slice(&1280u16.to_be_bytes());
        fmt.extend_from_slice(&720u16.to_be_bytes());
        fmt.extend_from_slice(&30u16.to_be_bytes());
        wire.extend_from_slice(&encode_packet_frame(PKT_VIDEO_FORMAT, &fmt));
        // Rate config 4500 kbps manual
        let mut rate = Vec::new();
        rate.extend_from_slice(&4500u32.to_be_bytes());
        rate.push(1);
        wire.extend_from_slice(&encode_packet_frame(PKT_RATE_CONFIG, &rate));
        // Audio config enable
        wire.extend_from_slice(&encode_packet_frame(PKT_AUDIO_CONFIG, &[1]));

        let mut reader = Cursor::new(wire);
        assert_eq!(
            read_packet(&mut reader).unwrap(),
            Some(Packet::AudioPcm(0, vec![0u8; 16]))
        );
        assert_eq!(read_packet(&mut reader).unwrap(), Some(Packet::Pause));
        assert_eq!(read_packet(&mut reader).unwrap(), Some(Packet::Resume));
        assert_eq!(
            read_packet(&mut reader).unwrap(),
            Some(Packet::VideoFormat(VideoFormat {
                width: 1280,
                height: 720,
                fps: 30,
                color: VideoColor::Sdr,
            }))
        );
        assert_eq!(
            read_packet(&mut reader).unwrap(),
            Some(Packet::RateConfig {
                requested_kbps: 4500,
                manual: true,
            })
        );
        assert_eq!(
            read_packet(&mut reader).unwrap(),
            Some(Packet::AudioConfig { enabled: true })
        );
        assert_eq!(read_packet(&mut reader).unwrap(), None);

        for kind in [PKT_VIDEO_FRAME, PKT_AUDIO_PCM] {
            assert!(read_packet(&mut Cursor::new([kind, 0, 0, 0, 7])).is_err());
            assert!(read_packet(&mut Cursor::new([kind, 0, 0, 0, 8, 0])).is_err());
        }
        // Reject bad flags, misaligned PCM, unknown type, huge length, truncated header.
        let bad_flags = encode_packet_frame(PKT_VIDEO_FRAME, &[0x02, 0, 0, 0, 1, 0x65]);
        assert!(read_packet(&mut Cursor::new(bad_flags)).is_err());

        let bad_pcm = encode_packet_frame(PKT_AUDIO_PCM, &[0u8; 12]);
        assert!(read_packet(&mut Cursor::new(bad_pcm)).is_err());

        let bad_type = encode_packet_frame(0x7f, &[]);
        assert!(read_packet(&mut Cursor::new(bad_type)).is_err());

        let huge_len = [PKT_VIDEO_FRAME, 0xff, 0xff, 0xff, 0xff];
        assert!(read_packet(&mut Cursor::new(huge_len)).is_err());

        let truncated = [PKT_PAUSE, 0x00, 0x00];
        assert!(read_packet(&mut Cursor::new(truncated)).is_err());
    }

    #[test]
    fn redact_secrets_strips_pin_and_session() {
        let redacted = redact_secrets(
            "failed with pin=deadbeef and session=topsecret!",
            &["deadbeef", "topsecret"],
        );
        assert_eq!(redacted, "failed with pin=[redacted] and session=[redacted]!");
    }
}
