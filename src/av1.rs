//! AV1 bitstream inspection and IVF container framing shared by the codec
//! probe and the rendition worker. Pure Rust, no codec library.
//!
//! Temporal units are sequences of size-delimited OBUs (`obu_has_size_field`
//! set), as carried in IVF and in the native AV1 media envelope.

use std::io::{Read, Seek, SeekFrom, Write};
pub mod order;

use anyhow::{Result, bail, ensure};
use bytes::Bytes;
use serde::Serialize;

pub const IVF_HEADER_LEN: usize = 32;
pub const IVF_FRAME_HEADER_LEN: usize = 12;

const OBU_SEQUENCE_HEADER: u8 = 1;
const OBU_FRAME_HEADER: u8 = 3;
const OBU_FRAME: u8 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct IvfHeader {
    pub width: u16,
    pub height: u16,
    /// Time base denominator: one timestamp tick is `fps_den / fps_num` seconds.
    pub fps_num: u32,
    pub fps_den: u32,
    pub frame_count: u32,
}

impl IvfHeader {
    pub fn parse(buf: &[u8; IVF_HEADER_LEN]) -> Result<Self> {
        ensure!(&buf[0..4] == b"DKIF", "invalid IVF magic");
        let version = u16::from_le_bytes([buf[4], buf[5]]);
        ensure!(version == 0, "unsupported IVF version {version}");
        let header_len = u16::from_le_bytes([buf[6], buf[7]]);
        ensure!(
            usize::from(header_len) == IVF_HEADER_LEN,
            "unexpected IVF header length {header_len}"
        );
        ensure!(&buf[8..12] == b"AV01", "expected AV01 IVF fourcc");
        let width = u16::from_le_bytes([buf[12], buf[13]]);
        let height = u16::from_le_bytes([buf[14], buf[15]]);
        let fps_num = u32::from_le_bytes(buf[16..20].try_into()?);
        let fps_den = u32::from_le_bytes(buf[20..24].try_into()?);
        let frame_count = u32::from_le_bytes(buf[24..28].try_into()?);
        ensure!(width > 0 && height > 0, "invalid IVF dimensions");
        ensure!(fps_num > 0 && fps_den > 0, "invalid IVF timebase");
        Ok(Self {
            width,
            height,
            fps_num,
            fps_den,
            frame_count,
        })
    }

    pub fn read<R: Read>(reader: &mut R) -> Result<Self> {
        let mut buf = [0u8; IVF_HEADER_LEN];
        reader.read_exact(&mut buf)?;
        Self::parse(&buf)
    }

    pub fn to_bytes(&self) -> [u8; IVF_HEADER_LEN] {
        let mut buf = [0u8; IVF_HEADER_LEN];
        buf[0..4].copy_from_slice(b"DKIF");
        buf[4..6].copy_from_slice(&0u16.to_le_bytes());
        buf[6..8].copy_from_slice(&(IVF_HEADER_LEN as u16).to_le_bytes());
        buf[8..12].copy_from_slice(b"AV01");
        buf[12..14].copy_from_slice(&self.width.to_le_bytes());
        buf[14..16].copy_from_slice(&self.height.to_le_bytes());
        buf[16..20].copy_from_slice(&self.fps_num.to_le_bytes());
        buf[20..24].copy_from_slice(&self.fps_den.to_le_bytes());
        buf[24..28].copy_from_slice(&self.frame_count.to_le_bytes());
        buf
    }

    pub fn write<W: Write>(&self, writer: &mut W) -> Result<()> {
        writer.write_all(&self.to_bytes())?;
        Ok(())
    }

    pub fn patch_frame_count<W: Write + Seek>(writer: &mut W, frame_count: u32) -> Result<()> {
        writer.seek(SeekFrom::Start(24))?;
        writer.write_all(&frame_count.to_le_bytes())?;
        writer.seek(SeekFrom::End(0))?;
        Ok(())
    }
}

/// IVF frame header: `(payload size, pts)`.
pub fn ivf_frame_header(hdr: &[u8; IVF_FRAME_HEADER_LEN]) -> (usize, u64) {
    let size = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
    let mut pts = [0u8; 8];
    pts.copy_from_slice(&hdr[4..12]);
    (size, u64::from_le_bytes(pts))
}

pub fn ivf_frame_header_bytes(size: u32, pts: u64) -> [u8; IVF_FRAME_HEADER_LEN] {
    let mut hdr = [0u8; IVF_FRAME_HEADER_LEN];
    hdr[0..4].copy_from_slice(&size.to_le_bytes());
    hdr[4..12].copy_from_slice(&pts.to_le_bytes());
    hdr
}

#[derive(Debug, Clone)]
pub struct IvfFrame {
    pub pts: u64,
    pub payload: Bytes,
    pub is_keyframe: bool,
    pub has_sequence_header: bool,
}

impl IvfFrame {
    pub fn read_next<R: Read>(reader: &mut R, max_frame_bytes: usize) -> Result<Option<Self>> {
        let mut hdr = [0u8; IVF_FRAME_HEADER_LEN];
        let mut filled = 0usize;
        while filled < hdr.len() {
            match reader.read(&mut hdr[filled..])? {
                0 if filled == 0 => return Ok(None),
                0 => bail!("truncated IVF frame header"),
                n => filled += n,
            }
        }
        let (size, pts) = ivf_frame_header(&hdr);
        ensure!(
            (1..=max_frame_bytes).contains(&size),
            "IVF frame size {size} exceeds relay payload limit {max_frame_bytes}"
        );
        let mut payload = vec![0u8; size];
        reader.read_exact(&mut payload)?;
        let info = analyze_av1_temporal_unit(&payload);
        Ok(Some(Self {
            pts,
            payload: Bytes::from(payload),
            is_keyframe: info.is_keyframe,
            has_sequence_header: info.has_sequence_header,
        }))
    }

    pub fn write_raw<W: Write>(writer: &mut W, pts: u64, payload: &[u8]) -> Result<()> {
        writer.write_all(&ivf_frame_header_bytes(u32::try_from(payload.len())?, pts))?;
        writer.write_all(payload)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Av1FrameInfo {
    pub is_keyframe: bool,
    pub has_sequence_header: bool,
}

fn read_leb128(data: &[u8], pos: &mut usize) -> Option<usize> {
    let mut value: u64 = 0;
    for shift in 0..8 {
        let byte = *data.get(*pos)?;
        *pos += 1;
        value |= u64::from(byte & 0x7F) << (shift * 7);
        if (byte & 0x80) == 0 {
            return usize::try_from(value).ok();
        }
    }
    None
}

/// One OBU: `(obu_type, whole OBU including header, payload)`. Stops at the
/// first malformed OBU.
fn obus(data: &[u8]) -> impl Iterator<Item = (u8, &[u8], &[u8])> {
    let mut pos = 0usize;
    std::iter::from_fn(move || {
        let start = pos;
        let header = *data.get(pos)?;
        pos += 1;
        if (header & 0x80) != 0 {
            pos = data.len();
            return None; // obu_forbidden_bit must be 0
        }
        if (header & 0x04) != 0 {
            if pos >= data.len() {
                return None;
            }
            pos += 1;
        }
        let size = if (header & 0x02) != 0 {
            read_leb128(data, &mut pos)?
        } else {
            data.len().saturating_sub(pos)
        };
        let end = pos.checked_add(size).filter(|&end| end <= data.len());
        let Some(end) = end else {
            pos = data.len();
            return None;
        };
        let payload_start = pos;
        pos = end;
        Some((
            (header >> 3) & 0x0F,
            &data[start..end],
            &data[payload_start..end],
        ))
    })
}

/// Inspects size-delimited AV1 OBUs in an IVF temporal unit to determine
/// whether this frame is a KEY_FRAME and whether it includes an OBU_SEQUENCE_HEADER.
pub fn analyze_av1_temporal_unit(data: &[u8]) -> Av1FrameInfo {
    let mut info = Av1FrameInfo::default();
    for (obu_type, _, payload) in obus(data) {
        match obu_type {
            OBU_SEQUENCE_HEADER => info.has_sequence_header = true,
            OBU_FRAME_HEADER | OBU_FRAME => {
                if let Some(&first) = payload.first() {
                    let show_existing_frame = (first & 0x80) != 0;
                    if !show_existing_frame && (first >> 5) & 0x03 == 0 {
                        info.is_keyframe = true;
                    }
                }
            }
            _ => {}
        }
    }
    info
}

/// Extracts the raw OBU_SEQUENCE_HEADER bytes (including OBU header and size field)
/// from an AV1 temporal unit so a receiver can prepend it on recovery if absent.
pub fn extract_sequence_header_obu(data: &[u8]) -> Option<Bytes> {
    obus(data)
        .find(|(obu_type, _, _)| *obu_type == OBU_SEQUENCE_HEADER)
        .map(|(_, whole, _)| Bytes::copy_from_slice(whole))
}

/// The parts of an AV1 sequence header that decide whether a stream can be
/// decoded and how its colour is to be interpreted (AV1 spec 5.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SequenceHeader {
    pub profile: u8,
    pub max_width: u32,
    pub max_height: u32,
    pub bit_depth: u8,
    pub mono_chrome: bool,
    pub subsampling_x: bool,
    pub subsampling_y: bool,
    /// ISO/IEC 23091-4 code points; 2 means unspecified.
    pub color_primaries: u8,
    pub transfer_characteristics: u8,
    pub matrix_coefficients: u8,
    pub full_range: bool,
    pub film_grain: bool,
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn f(&mut self, n: u32) -> Result<u32> {
        let mut value = 0u32;
        for _ in 0..n {
            let byte = *self
                .data
                .get(self.pos / 8)
                .ok_or_else(|| anyhow::anyhow!("truncated sequence header"))?;
            value = (value << 1) | u32::from((byte >> (7 - self.pos % 8)) & 1);
            self.pos += 1;
        }
        Ok(value)
    }

    fn flag(&mut self) -> Result<bool> {
        Ok(self.f(1)? == 1)
    }

    fn uvlc(&mut self) -> Result<()> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
            ensure!(zeros < 32, "invalid uvlc");
        }
        self.f(zeros)?;
        Ok(())
    }
}

impl SequenceHeader {
    /// Parse the first sequence header OBU of a temporal unit, if any.
    pub fn find(temporal_unit: &[u8]) -> Option<Result<Self>> {
        obus(temporal_unit)
            .find(|(obu_type, _, _)| *obu_type == OBU_SEQUENCE_HEADER)
            .map(|(_, _, payload)| Self::parse(payload))
    }

    /// Parse a sequence header OBU payload.
    pub fn parse(payload: &[u8]) -> Result<Self> {
        let mut b = Bits {
            data: payload,
            pos: 0,
        };
        let profile = b.f(3)? as u8;
        ensure!(profile <= 2, "invalid seq_profile {profile}");
        let _still_picture = b.flag()?;
        let reduced = b.flag()?;
        if reduced {
            b.f(5)?; // seq_level_idx[0]
        } else {
            let mut decoder_model_info = false;
            let mut buffer_delay_length = 0;
            if b.flag()? {
                // timing_info
                b.f(32)?;
                b.f(32)?;
                if b.flag()? {
                    b.uvlc()?;
                }
                decoder_model_info = b.flag()?;
                if decoder_model_info {
                    buffer_delay_length = b.f(5)? + 1;
                    b.f(32)?;
                    b.f(5)?;
                    b.f(5)?;
                }
            }
            let initial_display_delay = b.flag()?;
            let operating_points = b.f(5)? + 1;
            for _ in 0..operating_points {
                b.f(12)?; // operating_point_idc
                if b.f(5)? > 7 {
                    b.f(1)?; // seq_tier
                }
                if decoder_model_info && b.flag()? {
                    b.f(buffer_delay_length)?;
                    b.f(buffer_delay_length)?;
                    b.f(1)?;
                }
                if initial_display_delay && b.flag()? {
                    b.f(4)?;
                }
            }
        }
        let width_bits = b.f(4)? + 1;
        let height_bits = b.f(4)? + 1;
        let max_width = b.f(width_bits)? + 1;
        let max_height = b.f(height_bits)? + 1;
        if !reduced && b.flag()? {
            b.f(4)?;
            b.f(3)?;
        }
        b.f(3)?; // use_128x128_superblock, enable_filter_intra, enable_intra_edge_filter
        if !reduced {
            b.f(4)?; // interintra, masked compound, warped motion, dual filter
            let order_hint = b.flag()?;
            if order_hint {
                b.f(2)?; // jnt_comp, ref_frame_mvs
            }
            let screen_content = if b.flag()? { 2 } else { b.f(1)? };
            if screen_content > 0 && !b.flag()? {
                b.f(1)?; // seq_force_integer_mv
            }
            if order_hint {
                b.f(3)?;
            }
        }
        b.f(3)?; // superres, cdef, restoration

        // color_config
        let high_bitdepth = b.flag()?;
        let bit_depth = match (profile, high_bitdepth) {
            (2, true) => {
                if b.flag()? {
                    12
                } else {
                    10
                }
            }
            (_, true) => 10,
            (_, false) => 8,
        };
        let mono_chrome = profile != 1 && b.flag()?;
        let (mut cp, mut tc, mut mc) = (2, 2, 2);
        if b.flag()? {
            cp = b.f(8)? as u8;
            tc = b.f(8)? as u8;
            mc = b.f(8)? as u8;
        }
        let (full_range, ss_x, ss_y);
        if mono_chrome {
            full_range = b.flag()?;
            (ss_x, ss_y) = (true, true);
        } else if cp == 1 && tc == 13 && mc == 0 {
            full_range = true;
            (ss_x, ss_y) = (false, false);
        } else {
            full_range = b.flag()?;
            (ss_x, ss_y) = match profile {
                0 => (true, true),
                1 => (false, false),
                _ if bit_depth == 12 => {
                    let x = b.flag()?;
                    (x, x && b.flag()?)
                }
                _ => (true, false),
            };
            if ss_x && ss_y {
                b.f(2)?; // chroma_sample_position
            }
        }
        if !mono_chrome {
            b.f(1)?; // separate_uv_delta_q
        }
        let film_grain = b.flag()?;
        Ok(Self {
            profile,
            max_width,
            max_height,
            bit_depth,
            mono_chrome,
            subsampling_x: ss_x,
            subsampling_y: ss_y,
            color_primaries: cp,
            transfer_characteristics: tc,
            matrix_coefficients: mc,
            full_range,
            film_grain,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sequence header OBU payloads produced locally by FFmpeg 8.0.1 av1_nvenc
    /// (RTX 5090) for 1280x720: 8-bit BT.709 SDR and 10-bit BT.2020 PQ.
    const NVENC_720P_SDR: [u8; 14] = [
        0x00, 0x00, 0x00, 0x2d, 0x4c, 0xff, 0xb3, 0xc0, 0x21, 0x99, 0x01, 0x01, 0x01, 0x04,
    ];
    const NVENC_720P_PQ: [u8; 14] = [
        0x00, 0x00, 0x00, 0x2d, 0x4c, 0xff, 0xb3, 0xc0, 0x21, 0x9d, 0x09, 0x10, 0x09, 0x04,
    ];

    #[test]
    fn parses_real_encoder_sequence_headers() {
        let sdr = SequenceHeader::parse(&NVENC_720P_SDR).unwrap();
        assert_eq!(
            (sdr.max_width, sdr.max_height, sdr.bit_depth),
            (1280, 720, 8)
        );
        assert_eq!(
            (
                sdr.color_primaries,
                sdr.transfer_characteristics,
                sdr.matrix_coefficients
            ),
            (1, 1, 1)
        );
        assert!(sdr.subsampling_x && sdr.subsampling_y && !sdr.full_range && !sdr.mono_chrome);
        let pq = SequenceHeader::parse(&NVENC_720P_PQ).unwrap();
        assert_eq!(pq.bit_depth, 10);
        assert_eq!(
            (
                pq.color_primaries,
                pq.transfer_characteristics,
                pq.matrix_coefficients
            ),
            (9, 16, 9)
        );
        // Found inside a temporal unit: TD + sequence header OBU.
        let mut tu = vec![0x12, 0x00, 0x0a, 14];
        tu.extend_from_slice(&NVENC_720P_SDR);
        assert_eq!(SequenceHeader::find(&tu).unwrap().unwrap(), sdr);
        assert!(SequenceHeader::find(&[0x12, 0x00]).is_none());
    }

    #[test]
    fn parses_reduced_and_full_sequence_headers() {
        // Reduced still picture header: profile 0, still, reduced, level 0,
        // 4+4 bit sizes, 16x16, no colour description, studio range.
        let mut w = BitWriter::default();
        w.put(0, 3);
        w.put(1, 1);
        w.put(1, 1);
        w.put(0, 5);
        w.put(3, 4);
        w.put(3, 4);
        w.put(15, 4);
        w.put(15, 4);
        w.put(0, 3); // sb, filter intra, edge
        w.put(0, 3); // superres, cdef, restoration
        w.put(0, 1); // high_bitdepth
        w.put(0, 1); // mono
        w.put(1, 1); // colour description
        w.put(9, 8);
        w.put(16, 8);
        w.put(9, 8);
        w.put(0, 1); // range
        w.put(0, 2); // csp
        w.put(0, 1); // uv delta
        w.put(1, 1); // film grain
        let h = SequenceHeader::parse(&w.bytes).unwrap();
        assert_eq!((h.max_width, h.max_height, h.bit_depth), (16, 16, 8));
        assert_eq!(
            (
                h.color_primaries,
                h.transfer_characteristics,
                h.matrix_coefficients
            ),
            (9, 16, 9)
        );
        assert!(h.subsampling_x && h.subsampling_y && h.film_grain && !h.full_range);
        assert!(SequenceHeader::parse(&w.bytes[..3]).is_err());
    }

    #[derive(Default)]
    struct BitWriter {
        bytes: Vec<u8>,
        bits: usize,
    }

    impl BitWriter {
        fn put(&mut self, value: u32, n: u32) {
            for i in (0..n).rev() {
                if self.bits.is_multiple_of(8) {
                    self.bytes.push(0);
                }
                let bit = ((value >> i) & 1) as u8;
                *self.bytes.last_mut().unwrap() |= bit << (7 - self.bits % 8);
                self.bits += 1;
            }
        }
    }
}
