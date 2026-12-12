//! Pure-Rust IVF container I/O, AV1 OBU keyframe/sequence-header inspection,
//! wire framing for `noise_relay::frame`, and encoded frame size statistics.

use anyhow::{Result, ensure};
use bytes::{BufMut, Bytes, BytesMut};
use serde::Serialize;

pub use noise_relay::av1::{IvfFrame, IvfHeader, extract_sequence_header_obu};

pub const WIRE_HEADER_LEN: usize = 32;
pub const WIRE_VERSION: u8 = noise_relay::frame::CALIBRATION_AV1_V1;
pub const MAX_CODEC_PAYLOAD: usize = noise_relay::frame::MAX_FRAME - WIRE_HEADER_LEN;

pub const FLAG_KEYFRAME: u8 = 1 << 0;
pub const FLAG_SEQ_HEADER: u8 = 1 << 1;
pub const FLAG_RECOVERY: u8 = 1 << 2;
pub const FLAG_WARMUP: u8 = 1 << 3;

#[derive(Debug, Clone)]
pub struct CodecPacket {
    pub track: u8,
    pub flags: u8,
    pub sequence: u32,
    pub epoch: u32,
    pub pts: u64,
    pub send_offset_us: u64,
    pub payload: Bytes,
}

impl CodecPacket {
    pub fn is_keyframe(&self) -> bool {
        (self.flags & FLAG_KEYFRAME) != 0
    }

    pub fn has_sequence_header(&self) -> bool {
        (self.flags & FLAG_SEQ_HEADER) != 0
    }

    pub fn is_recovery(&self) -> bool {
        (self.flags & FLAG_RECOVERY) != 0
    }

    pub fn encode(&self) -> Result<Bytes> {
        ensure!(
            matches!(self.track, 1 | 2),
            "invalid codec track {}",
            self.track
        );
        ensure!(
            (1..=MAX_CODEC_PAYLOAD).contains(&self.payload.len()),
            "encoded payload length {} out of bounds (max {MAX_CODEC_PAYLOAD})",
            self.payload.len()
        );
        let mut out = BytesMut::with_capacity(WIRE_HEADER_LEN + self.payload.len());
        out.put_u8(self.track);
        out.put_u8(WIRE_VERSION);
        out.put_u8(self.flags);
        out.put_u8(0);
        out.put_u32(self.sequence);
        out.put_u32(self.epoch);
        out.put_u64(self.pts);
        out.put_u64(self.send_offset_us);
        out.put_u32(u32::try_from(self.payload.len())?);
        out.extend_from_slice(&self.payload);
        Ok(out.freeze())
    }

    pub fn decode(raw: Bytes) -> Result<Self> {
        ensure!(
            raw.len() > WIRE_HEADER_LEN,
            "codec packet shorter than header ({})",
            raw.len()
        );
        let track = raw[0];
        let version = raw[1];
        let flags = raw[2];
        ensure!(matches!(track, 1 | 2), "unexpected track {track}");
        ensure!(
            version == WIRE_VERSION,
            "unsupported wire version {version}"
        );
        let sequence = u32::from_be_bytes(raw[4..8].try_into()?);
        let epoch = u32::from_be_bytes(raw[8..12].try_into()?);
        let pts = u64::from_be_bytes(raw[12..20].try_into()?);
        let send_offset_us = u64::from_be_bytes(raw[20..28].try_into()?);
        let payload_len = u32::from_be_bytes(raw[28..32].try_into()?) as usize;
        let payload = raw.slice(WIRE_HEADER_LEN..);
        ensure!(
            payload.len() == payload_len && payload_len <= MAX_CODEC_PAYLOAD,
            "payload length mismatch: header={payload_len} actual={}",
            payload.len()
        );
        Ok(Self {
            track,
            flags,
            sequence,
            epoch,
            pts,
            send_offset_us,
            payload,
        })
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SizeStats {
    pub count: usize,
    pub total_bytes: u64,
    pub min_bytes: usize,
    pub mean_bytes: f64,
    pub p50_bytes: usize,
    pub p95_bytes: usize,
    pub max_bytes: usize,
    pub keyframe_count: usize,
    pub keyframe_mean_bytes: f64,
    pub keyframe_max_bytes: usize,
    pub inter_count: usize,
    pub inter_mean_bytes: f64,
    pub inter_max_bytes: usize,
    pub spike_ratio_max_to_mean: f64,
}

impl SizeStats {
    pub fn from_samples(samples: &[(usize, bool)]) -> Self {
        if samples.is_empty() {
            return Self::default();
        }
        let mut all: Vec<usize> = samples.iter().map(|&(sz, _)| sz).collect();
        all.sort_unstable();
        let total_bytes: u64 = all.iter().map(|&v| v as u64).sum();
        let mean_bytes = total_bytes as f64 / all.len() as f64;
        let p50_bytes = percentile_usize(&all, 50);
        let p95_bytes = percentile_usize(&all, 95);
        let min_bytes = all[0];
        let max_bytes = *all.last().unwrap_or(&0);

        let mut kf_count = 0usize;
        let mut kf_total = 0u64;
        let mut kf_max = 0usize;
        let mut inter_count = 0usize;
        let mut inter_total = 0u64;
        let mut inter_max = 0usize;
        for &(sz, is_kf) in samples {
            if is_kf {
                kf_count += 1;
                kf_total += sz as u64;
                kf_max = kf_max.max(sz);
            } else {
                inter_count += 1;
                inter_total += sz as u64;
                inter_max = inter_max.max(sz);
            }
        }
        Self {
            count: all.len(),
            total_bytes,
            min_bytes,
            mean_bytes,
            p50_bytes,
            p95_bytes,
            max_bytes,
            keyframe_count: kf_count,
            keyframe_mean_bytes: if kf_count > 0 {
                kf_total as f64 / kf_count as f64
            } else {
                0.0
            },
            keyframe_max_bytes: kf_max,
            inter_count,
            inter_mean_bytes: if inter_count > 0 {
                inter_total as f64 / inter_count as f64
            } else {
                0.0
            },
            inter_max_bytes: inter_max,
            spike_ratio_max_to_mean: if mean_bytes > 0.0 {
                max_bytes as f64 / mean_bytes
            } else {
                0.0
            },
        }
    }
}

pub fn percentile_usize(sorted: &[usize], pct: usize) -> usize {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (sorted.len() * pct).div_ceil(100);
    sorted[rank.saturating_sub(1).min(sorted.len() - 1)]
}

pub fn percentile_u64(sorted: &[u64], pct: usize) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    let rank = (sorted.len() * pct).div_ceil(100);
    Some(sorted[rank.saturating_sub(1).min(sorted.len() - 1)])
}

/// [`percentile_u64`] over observations where a miss is `u64::MAX`; a ranked miss is `None`.
#[cfg(feature = "opus-audio")]
pub fn percentile_with_misses(sorted: &[u64], pct: usize) -> Option<u64> {
    percentile_u64(sorted, pct).filter(|&v| v != u64::MAX)
}

/// Rank against every scheduled frame. Missing observations rank after any finite latency.
pub fn scheduled_p95(sorted_observations: &[u64], scheduled: u32) -> Option<u64> {
    let rank = (u64::from(scheduled) * 95).div_ceil(100);
    sorted_observations
        .get(usize::try_from(rank.checked_sub(1)?).ok()?)
        .copied()
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn scheduled_percentile_keeps_missing_frames_in_the_denominator() {
        let observed: Vec<u64> = (1..=19).collect();
        assert_eq!(percentile_u64(&observed, 95), Some(19));
        assert_eq!(scheduled_p95(&observed, 20), Some(19));
        assert_eq!(scheduled_p95(&observed[..18], 20), None);
        assert_eq!(scheduled_p95(&[], 0), None);
        assert_eq!(scheduled_p95(&observed, 19), Some(19));
    }

    #[test]
    fn ivf_roundtrip_and_av1_keyframe_detection() -> Result<()> {
        let mut buf = Vec::new();
        let header = IvfHeader {
            width: 3840,
            height: 2160,
            fps_num: 120,
            fps_den: 1,
            frame_count: 2,
        };
        header.write(&mut buf)?;

        // Keyframe TU: TD(0) + SEQ_HDR(3 bytes) + FRAME_HDR(first byte 0x00 => show_existing=0, KEY_FRAME=0)
        let kf_payload = [
            0x12u8, 0x00, 0x0A, 0x03, 0x01, 0x02, 0x03, 0x1A, 0x02, 0x00, 0x00,
        ];
        // Inter TU: TD(0) + FRAME_HDR(first byte 0x30 => show_existing=0, INTER_FRAME=1)
        let inter_payload = [0x12u8, 0x00, 0x1A, 0x02, 0x30, 0x04];

        IvfFrame::write_raw(&mut buf, 0, &kf_payload)?;
        IvfFrame::write_raw(&mut buf, 1, &inter_payload)?;

        let mut cursor = Cursor::new(buf);
        let parsed = IvfHeader::read(&mut cursor)?;
        assert_eq!(parsed, header);

        let f0 = IvfFrame::read_next(&mut cursor, MAX_CODEC_PAYLOAD)?.unwrap();
        assert_eq!(f0.pts, 0);
        assert!(f0.is_keyframe);
        assert!(f0.has_sequence_header);
        assert_eq!(
            extract_sequence_header_obu(&f0.payload).as_deref(),
            Some(&[0x0A, 0x03, 0x01, 0x02, 0x03][..])
        );

        let f1 = IvfFrame::read_next(&mut cursor, MAX_CODEC_PAYLOAD)?.unwrap();
        assert_eq!(f1.pts, 1);
        assert!(!f1.is_keyframe);
        assert!(!f1.has_sequence_header);

        assert!(IvfFrame::read_next(&mut cursor, MAX_CODEC_PAYLOAD)?.is_none());
        Ok(())
    }

    #[test]
    fn wire_envelope_roundtrip() -> Result<()> {
        let pkt = CodecPacket {
            track: 2,
            flags: FLAG_KEYFRAME | FLAG_SEQ_HEADER | FLAG_RECOVERY,
            sequence: 42,
            epoch: 3,
            pts: 99,
            send_offset_us: 123_456,
            payload: Bytes::from_static(&[0x12, 0x00, 0x0A, 0x01, 0xAA]),
        };
        let encoded = pkt.encode()?;
        assert_eq!(encoded[0], 2);
        let decoded = CodecPacket::decode(encoded)?;
        assert_eq!(decoded.track, 2);
        assert_eq!(decoded.sequence, 42);
        assert_eq!(decoded.epoch, 3);
        assert_eq!(decoded.pts, 99);
        assert_eq!(decoded.send_offset_us, 123_456);
        assert!(decoded.is_keyframe());
        assert!(decoded.has_sequence_header());
        assert!(decoded.is_recovery());
        assert_eq!(decoded.payload, pkt.payload);
        Ok(())
    }
}
