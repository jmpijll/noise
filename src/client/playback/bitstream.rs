//! Host-side inspection of H.264, H.265 and VP9 frames before they reach a
//! hardware decoder. Only the fields that decide surface geometry, bit depth
//! and colour are read; everything else is skipped by its coded length.
//!
//! The parsers never index past their input: a truncated or malformed header
//! is an error, not a guess.
use crate::client::publish::VideoColor;
use anyhow::{Context, Result, bail, ensure};

/// Visible size and signal class of an independent picture.
pub(super) type Format = ((u32, u32), VideoColor);

/// What one H.26x access unit carries.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct AccessUnit {
    /// An IDR picture (H.264) or an IRAP picture (H.265).
    pub random_access: bool,
    /// Every parameter set a decoder needs to start at this unit.
    pub parameter_sets: bool,
}

/// Split an Annex-B access unit into NAL units without their start codes.
/// A length-prefixed (AVCC/HVCC) unit is rejected: NVDEC would not decode it.
pub(super) fn annex_b_nals(data: &[u8]) -> Result<Vec<&[u8]>> {
    let mut nals = Vec::new();
    let mut zeros = 0usize;
    let mut start = None;
    for (index, &byte) in data.iter().enumerate() {
        if byte == 1 && zeros >= 2 {
            match start {
                // Zero bytes before a start code belong to it, not to the NAL.
                Some(begin) => nals.push(&data[begin..index - zeros]),
                None => ensure!(index == zeros, "access unit is not Annex-B framed"),
            }
            start = Some(index + 1);
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
    }
    let begin = start.context("access unit has no Annex-B start code")?;
    // trailing_zero_8bits may follow the last NAL unit.
    nals.push(&data[begin..data.len() - zeros]);
    ensure!(
        nals.iter().all(|nal| !nal.is_empty()),
        "empty NAL unit in access unit"
    );
    Ok(nals)
}

/// Remove emulation prevention bytes (`00 00 03` becomes `00 00`).
fn rbsp(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &byte in nal {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        out.push(byte);
    }
    out
}

struct Bits<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    fn bit(&mut self) -> Result<bool> {
        let byte = self
            .data
            .get(self.position / 8)
            .context("truncated video header")?;
        let bit = byte >> (7 - self.position % 8) & 1;
        self.position += 1;
        Ok(bit != 0)
    }

    fn bits(&mut self, count: u32) -> Result<u32> {
        debug_assert!(count <= 32);
        let mut value = 0u32;
        for _ in 0..count {
            value = value << 1 | u32::from(self.bit()?);
        }
        Ok(value)
    }

    fn skip(&mut self, count: usize) -> Result<()> {
        ensure!(
            self.position + count <= self.data.len() * 8,
            "truncated video header"
        );
        self.position += count;
        Ok(())
    }

    /// Unsigned Exp-Golomb code.
    fn ue(&mut self) -> Result<u32> {
        let mut zeros = 0;
        while !self.bit()? {
            zeros += 1;
            ensure!(zeros <= 31, "invalid Exp-Golomb code");
        }
        Ok(((1u64 << zeros) - 1 + u64::from(self.bits(zeros)?)) as u32)
    }

    /// Signed Exp-Golomb code.
    fn se(&mut self) -> Result<i32> {
        let code = i64::from(self.ue()?);
        Ok(if code % 2 == 1 {
            (code + 1) / 2
        } else {
            -(code / 2)
        } as i32)
    }

    /// `ue(v)` with an upper bound from the syntax.
    fn ue_max(&mut self, max: u32) -> Result<u32> {
        let value = self.ue()?;
        ensure!(value <= max, "video header value out of range");
        Ok(value)
    }
}

/// H.273 code points an 8-bit stream may carry on the SDR path. BT.601 is
/// accepted as VP8 already is; anything wide-gamut or full-range is not.
fn sdr_signal(primaries: u32, transfer: u32, matrix: u32, full_range: bool) -> Result<()> {
    ensure!(
        matches!(primaries, 1 | 2 | 5 | 6)
            && matches!(transfer, 1 | 2 | 4 | 5 | 6 | 13)
            && matches!(matrix, 1 | 2 | 5 | 6)
            && !full_range,
        "unsupported 8-bit colour signal (primaries {primaries}, transfer {transfer}, \
         matrix {matrix}, full range {full_range})"
    );
    Ok(())
}

/// `video_signal_type` as both H.264 and H.265 VUI code it, after the aspect
/// ratio and overscan fields. Returns primaries, transfer, matrix, full range.
fn vui_signal(bits: &mut Bits) -> Result<(u32, u32, u32, bool)> {
    // aspect_ratio_info_present_flag
    if bits.bit()? && bits.bits(8)? == 255 {
        bits.skip(32)?;
    }
    // overscan_info_present_flag, overscan_appropriate_flag
    if bits.bit()? {
        bits.skip(1)?;
    }
    let mut signal = (2, 2, 2, false);
    // video_signal_type_present_flag
    if bits.bit()? {
        bits.skip(3)?;
        signal.3 = bits.bit()?;
        // colour_description_present_flag
        if bits.bit()? {
            signal.0 = bits.bits(8)?;
            signal.1 = bits.bits(8)?;
            signal.2 = bits.bits(8)?;
        }
    }
    Ok(signal)
}

fn checked_size(width: i64, height: i64) -> Result<(u32, u32)> {
    ensure!(
        (2..=3840).contains(&width) && (2..=2160).contains(&height),
        "unsupported frame dimensions {width}x{height}"
    );
    Ok((width as u32, height as u32))
}

fn h264_scaling_list(bits: &mut Bits, size: usize) -> Result<()> {
    let (mut last, mut next) = (8i32, 8i32);
    for _ in 0..size {
        if next != 0 {
            let delta = bits.se()?;
            ensure!((-128..=127).contains(&delta), "invalid H.264 scaling delta");
            next = (last + delta).rem_euclid(256);
        }
        if next != 0 {
            last = next;
        }
    }
    Ok(())
}

/// Visible size and colour from an H.264 sequence parameter set NAL.
fn h264_sps(nal: &[u8]) -> Result<Format> {
    let data = rbsp(&nal[1..]);
    let mut bits = Bits::new(&data);
    let profile = bits.bits(8)?;
    bits.skip(16)?;
    bits.ue_max(31)?;
    let mut chroma = 1;
    if matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma = bits.ue_max(3)?;
        if chroma == 3 {
            bits.skip(1)?;
        }
        let depth = (bits.ue_max(6)?, bits.ue_max(6)?);
        ensure!(depth == (0, 0), "NVDEC H.264 playback requires 8-bit video");
        bits.skip(1)?;
        // seq_scaling_matrix_present_flag
        if bits.bit()? {
            for index in 0..if chroma == 3 { 12 } else { 8 } {
                if bits.bit()? {
                    h264_scaling_list(&mut bits, if index < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    ensure!(chroma == 1, "H.264 playback requires 4:2:0 video");
    bits.ue_max(12)?;
    match bits.ue_max(2)? {
        0 => {
            bits.ue_max(12)?;
        }
        1 => {
            bits.skip(1)?;
            bits.se()?;
            bits.se()?;
            for _ in 0..bits.ue_max(255)? {
                bits.se()?;
            }
        }
        _ => {}
    }
    bits.ue()?;
    bits.skip(1)?;
    let width = (i64::from(bits.ue_max(1 << 12)?) + 1) * 16;
    let height = (i64::from(bits.ue_max(1 << 12)?) + 1) * 16;
    ensure!(bits.bit()?, "interlaced H.264 is not supported");
    bits.skip(1)?;
    let mut crop = [0i64; 4];
    if bits.bit()? {
        for edge in &mut crop {
            *edge = i64::from(bits.ue_max(1 << 12)?) * 2;
        }
    }
    let [left, right, top, bottom] = crop;
    ensure!(
        left == 0 && top == 0,
        "H.264 cropping must keep the picture origin"
    );
    let signal = if bits.bit()? {
        vui_signal(&mut bits)?
    } else {
        (2, 2, 2, false)
    };
    sdr_signal(signal.0, signal.1, signal.2, signal.3)?;
    Ok((
        checked_size(width - right, height - bottom)?,
        VideoColor::Unspecified,
    ))
}

/// One H.265 `profile_tier_level` with the general profile present.
fn h265_profile_tier_level(bits: &mut Bits, sub_layers: u32) -> Result<()> {
    bits.skip(96)?;
    let mut present = Vec::new();
    for _ in 0..sub_layers {
        present.push((bits.bit()?, bits.bit()?));
    }
    if sub_layers > 0 {
        bits.skip(2 * (8 - sub_layers as usize))?;
    }
    for (profile, level) in present {
        bits.skip(if profile { 88 } else { 0 } + if level { 8 } else { 0 })?;
    }
    Ok(())
}

fn h265_scaling_list_data(bits: &mut Bits) -> Result<()> {
    for size in 0..4 {
        for _ in 0..if size == 3 { 2 } else { 6 } {
            // scaling_list_pred_mode_flag
            if !bits.bit()? {
                bits.ue()?;
                continue;
            }
            if size > 1 {
                bits.se()?;
            }
            for _ in 0..64.min(1 << (4 + (size << 1))) {
                bits.se()?;
            }
        }
    }
    Ok(())
}

/// Delta POC lists of one short-term reference picture set. Only their sizes
/// matter here, but inter-predicted sets derive those from the actual values.
#[derive(Default)]
struct ShortTermSet {
    negative: Vec<i32>,
    positive: Vec<i32>,
}

fn h265_short_term_set(bits: &mut Bits, earlier: &[ShortTermSet]) -> Result<ShortTermSet> {
    let mut set = ShortTermSet::default();
    // inter_ref_pic_set_prediction_flag; a parameter set always predicts
    // from the set immediately before.
    if !earlier.is_empty() && bits.bit()? {
        let reference = &earlier[earlier.len() - 1];
        let negative_step = bits.bit()?;
        let magnitude = i64::from(bits.ue_max(1 << 15)?) + 1;
        let step = (if negative_step { -magnitude } else { magnitude }) as i32;
        let count = reference.negative.len() + reference.positive.len();
        let mut kept = Vec::with_capacity(count + 1);
        for _ in 0..=count {
            // used_by_curr_pic_flag, otherwise use_delta_flag
            kept.push(bits.bit()? || bits.bit()?);
        }
        let negative = |index: usize| reference.negative[index] + step;
        let positive = |index: usize| reference.positive[index] + step;
        for index in (0..reference.positive.len()).rev() {
            if positive(index) < 0 && kept[reference.negative.len() + index] {
                set.negative.push(positive(index));
            }
        }
        if step < 0 && kept[count] {
            set.negative.push(step);
        }
        for (index, keep) in kept.iter().enumerate().take(reference.negative.len()) {
            if negative(index) < 0 && *keep {
                set.negative.push(negative(index));
            }
        }
        for index in (0..reference.negative.len()).rev() {
            if negative(index) > 0 && kept[index] {
                set.positive.push(negative(index));
            }
        }
        if step > 0 && kept[count] {
            set.positive.push(step);
        }
        for index in 0..reference.positive.len() {
            if positive(index) > 0 && kept[reference.negative.len() + index] {
                set.positive.push(positive(index));
            }
        }
    } else {
        let (negative, positive) = (bits.ue_max(16)?, bits.ue_max(16)?);
        let mut poc = 0i32;
        for _ in 0..negative {
            poc -= bits.ue_max(1 << 15)? as i32 + 1;
            bits.skip(1)?;
            set.negative.push(poc);
        }
        poc = 0;
        for _ in 0..positive {
            poc += bits.ue_max(1 << 15)? as i32 + 1;
            bits.skip(1)?;
            set.positive.push(poc);
        }
    }
    ensure!(
        set.negative.len() + set.positive.len() <= 16,
        "invalid H.265 reference picture set"
    );
    Ok(set)
}

/// Visible size and colour from an H.265 sequence parameter set NAL.
fn h265_sps(nal: &[u8]) -> Result<Format> {
    let data = rbsp(&nal[2..]);
    let mut bits = Bits::new(&data);
    bits.skip(4)?;
    let sub_layers = bits.bits(3)?;
    ensure!(sub_layers <= 6, "invalid H.265 sub-layer count");
    bits.skip(1)?;
    h265_profile_tier_level(&mut bits, sub_layers)?;
    bits.ue_max(15)?;
    let chroma = bits.ue_max(3)?;
    ensure!(chroma == 1, "H.265 playback requires 4:2:0 video");
    let width = i64::from(bits.ue_max(1 << 16)?);
    let height = i64::from(bits.ue_max(1 << 16)?);
    let mut window = [0i64; 4];
    // conformance_window_flag
    if bits.bit()? {
        for edge in &mut window {
            *edge = i64::from(bits.ue_max(1 << 16)?) * 2;
        }
    }
    let [left, right, top, bottom] = window;
    ensure!(
        left == 0 && top == 0,
        "H.265 conformance window must keep the picture origin"
    );
    let depth = (bits.ue_max(8)?, bits.ue_max(8)?);
    let poc_bits = bits.ue_max(12)? + 4;
    // sps_sub_layer_ordering_info_present_flag
    for _ in if bits.bit()? { 0 } else { sub_layers }..=sub_layers {
        bits.ue()?;
        bits.ue()?;
        bits.ue()?;
    }
    for _ in 0..6 {
        bits.ue()?;
    }
    // scaling_list_enabled_flag, sps_scaling_list_data_present_flag
    if bits.bit()? && bits.bit()? {
        h265_scaling_list_data(&mut bits)?;
    }
    bits.skip(2)?;
    // pcm_enabled_flag
    if bits.bit()? {
        bits.skip(8)?;
        bits.ue()?;
        bits.ue()?;
        bits.skip(1)?;
    }
    let mut sets = Vec::new();
    for _ in 0..bits.ue_max(64)? {
        let set = h265_short_term_set(&mut bits, &sets)?;
        sets.push(set);
    }
    // long_term_ref_pics_present_flag
    if bits.bit()? {
        for _ in 0..bits.ue_max(32)? {
            bits.skip(poc_bits as usize + 1)?;
        }
    }
    bits.skip(2)?;
    let signal = if bits.bit()? {
        vui_signal(&mut bits)?
    } else {
        (2, 2, 2, false)
    };
    let color = match (depth, signal) {
        ((2, 2), (9, 16, 9, false)) => VideoColor::Hdr,
        ((0, 0), (primaries, transfer, matrix, full_range)) => {
            sdr_signal(primaries, transfer, matrix, full_range)?;
            VideoColor::Unspecified
        }
        _ => bail!("unsupported H.265 bit depth or colour format"),
    };
    Ok((checked_size(width - right, height - bottom)?, color))
}

/// Classify the NAL units of an H.264 access unit.
pub(super) fn h264_access_unit(data: &[u8]) -> Result<AccessUnit> {
    let (mut idr, mut slice, mut sps, mut pps) = (false, false, false, false);
    for nal in annex_b_nals(data)? {
        ensure!(nal[0] & 0x80 == 0, "invalid H.264 NAL header");
        match nal[0] & 31 {
            1 => slice = true,
            5 => idr = true,
            7 => sps = true,
            8 => pps = true,
            _ => {}
        }
    }
    ensure!(
        idr != slice,
        "H.264 access unit must hold one kind of picture"
    );
    Ok(AccessUnit {
        random_access: idr,
        parameter_sets: sps && pps,
    })
}

/// Classify the NAL units of an H.265 access unit. Enhancement layers are ignored.
pub(super) fn h265_access_unit(data: &[u8]) -> Result<AccessUnit> {
    let (mut irap, mut trailing, mut vps, mut sps, mut pps) = (false, false, false, false, false);
    for nal in annex_b_nals(data)? {
        ensure!(
            nal.len() >= 2 && nal[0] & 0x80 == 0 && nal[1] & 7 != 0,
            "invalid H.265 NAL header"
        );
        if (nal[0] & 1) << 5 | nal[1] >> 3 != 0 {
            continue;
        }
        match nal[0] >> 1 {
            0..=9 => trailing = true,
            16..=21 => irap = true,
            32 => vps = true,
            33 => sps = true,
            34 => pps = true,
            _ => {}
        }
    }
    ensure!(
        irap != trailing,
        "H.265 access unit must hold one kind of picture"
    );
    Ok(AccessUnit {
        random_access: irap,
        parameter_sets: vps && sps && pps,
    })
}

/// Format of the sequence an H.264 random access unit starts.
pub(super) fn h264_format(data: &[u8]) -> Result<Format> {
    let nals = annex_b_nals(data)?;
    let sps = nals
        .iter()
        .find(|nal| nal[0] & 31 == 7)
        .context("missing H.264 sequence parameter set")?;
    h264_sps(sps)
}

/// Format of the sequence an H.265 random access unit starts.
pub(super) fn h265_format(data: &[u8]) -> Result<Format> {
    let nals = annex_b_nals(data)?;
    let sps = nals
        .iter()
        .find(|nal| nal.len() >= 2 && nal[0] >> 1 == 33 && (nal[0] & 1) << 5 | nal[1] >> 3 == 0)
        .context("missing H.265 sequence parameter set")?;
    h265_sps(sps)
}

/// A VP9 key frame's format, or `None` for any other well-formed frame.
/// Only profile 0 is playable: VP9 signals no transfer function, so a 10-bit
/// stream cannot be confirmed as PQ.
pub(super) fn vp9_key_format(data: &[u8]) -> Result<Option<Format>> {
    let mut bits = Bits::new(data);
    ensure!(bits.bits(2)? == 2, "invalid VP9 frame marker");
    let profile = bits.bits(1)? | bits.bits(1)? << 1;
    if profile == 3 {
        ensure!(!bits.bit()?, "invalid VP9 profile");
    }
    // show_existing_frame, then frame_type (0 is a key frame)
    if bits.bit()? || bits.bit()? {
        return Ok(None);
    }
    bits.skip(2)?;
    ensure!(
        bits.bits(24)? == 0x49_8342,
        "invalid VP9 key frame sync code"
    );
    ensure!(profile == 0, "NVDEC VP9 playback requires profile 0");
    let space = bits.bits(3)?;
    ensure!(
        matches!(space, 0..=3) && !bits.bit()?,
        "unsupported VP9 colour space or range"
    );
    let width = i64::from(bits.bits(16)?) + 1;
    let height = i64::from(bits.bits(16)?) + 1;
    Ok(Some((
        checked_size(width, height)?,
        VideoColor::Unspecified,
    )))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn scaling_list_checks_delta_before_addition() {
        for delta in [-129, -128, 127, 128, i32::MAX] {
            let mut writer = Writer::default();
            writer.se(delta);
            assert_eq!(
                h264_scaling_list(&mut Bits::new(&writer.bytes), 1).is_ok(),
                (-128..=127).contains(&delta)
            );
        }
    }

    /// Minimal MSB-first bit writer for building parameter sets.
    #[derive(Default)]
    pub struct Writer {
        bytes: Vec<u8>,
        used: usize,
    }

    impl Writer {
        pub fn bits(&mut self, value: u64, count: usize) -> &mut Self {
            for shift in (0..count).rev() {
                if self.used.is_multiple_of(8) {
                    self.bytes.push(0);
                }
                let last = self.bytes.len() - 1;
                let bit = value.checked_shr(shift as u32).unwrap_or(0) & 1;
                self.bytes[last] |= (bit as u8) << (7 - self.used % 8);
                self.used += 1;
            }
            self
        }
        pub fn flag(&mut self, value: bool) -> &mut Self {
            self.bits(u64::from(value), 1)
        }
        pub fn ue(&mut self, value: u32) -> &mut Self {
            let code = u64::from(value) + 1;
            let length = 64 - code.leading_zeros() as usize;
            self.bits(0, length - 1).bits(code, length)
        }
        pub fn se(&mut self, value: i32) -> &mut Self {
            self.ue(if value > 0 {
                value as u32 * 2 - 1
            } else {
                value.unsigned_abs() * 2
            })
        }
        /// Close the RBSP and insert emulation prevention bytes.
        pub fn nal(&mut self, header: &[u8]) -> Vec<u8> {
            self.flag(true);
            let mut out = header.to_vec();
            let mut zeros = 0;
            for &byte in &self.bytes {
                if zeros >= 2 && byte <= 3 {
                    out.push(3);
                    zeros = 0;
                }
                zeros = if byte == 0 { zeros + 1 } else { 0 };
                out.push(byte);
            }
            out
        }
    }

    pub fn annex_b(nals: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        for nal in nals {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
        }
        out
    }

    /// `vui` is primaries, transfer, matrix, full range.
    pub fn h264_sps_nal(
        profile: u8,
        mbs: (u32, u32),
        crop: [u32; 4],
        vui: Option<(u8, u8, u8, bool)>,
        depth: u32,
    ) -> Vec<u8> {
        let mut w = Writer::default();
        w.bits(u64::from(profile), 8).bits(0, 8).bits(31, 8).ue(0);
        if profile == 100 {
            // 4:2:0, bit depths, no transform bypass, a flat scaling matrix
            // with one explicit 4x4 list.
            w.ue(1).ue(depth).ue(depth).flag(false).flag(true);
            w.flag(true);
            for _ in 0..16 {
                w.se(1);
            }
            w.bits(0, 7);
        }
        w.ue(0).ue(0).ue(4).ue(1).flag(false);
        w.ue(mbs.0 - 1).ue(mbs.1 - 1).flag(true).flag(true);
        w.flag(crop != [0; 4]);
        if crop != [0; 4] {
            for edge in crop {
                w.ue(edge);
            }
        }
        w.flag(vui.is_some());
        if let Some((primaries, transfer, matrix, full)) = vui {
            // Extended sample aspect ratio, overscan, then the signal type.
            w.flag(true).bits(255, 8).bits(1, 16).bits(1, 16);
            w.flag(true).flag(false);
            w.flag(true).bits(5, 3).flag(full).flag(true);
            w.bits(u64::from(primaries), 8)
                .bits(u64::from(transfer), 8)
                .bits(u64::from(matrix), 8);
            w.bits(0, 5);
        }
        w.nal(&[0x67])
    }

    pub struct H265Sps {
        pub size: (u32, u32),
        pub window: [u32; 4],
        pub depth: u32,
        pub vui: Option<(u8, u8, u8, bool)>,
        /// Exercise sub-layers, scaling lists, PCM, predicted reference
        /// picture sets and long-term pictures before the VUI.
        pub elaborate: bool,
    }

    pub fn h265_sps_nal(sps: &H265Sps) -> Vec<u8> {
        let mut w = Writer::default();
        let sub_layers = if sps.elaborate { 2 } else { 0 };
        w.bits(0, 4).bits(sub_layers, 3).flag(true);
        w.bits(1, 8).bits(0x6000_0000, 32).bits(0, 48).bits(120, 8);
        if sps.elaborate {
            // The first sub-layer carries a profile and a level, the second
            // only a level; six alignment pairs follow.
            w.bits(0b1101, 4).bits(0, 12);
            w.bits(1, 8).bits(0, 80).bits(90, 8).bits(93, 8);
        }
        w.ue(0).ue(1).ue(sps.size.0).ue(sps.size.1);
        w.flag(sps.window != [0; 4]);
        if sps.window != [0; 4] {
            for edge in sps.window {
                w.ue(edge);
            }
        }
        w.ue(sps.depth).ue(sps.depth).ue(4);
        w.flag(sps.elaborate);
        for _ in 0..if sps.elaborate { sub_layers + 1 } else { 1 } {
            w.ue(4).ue(0).ue(0);
        }
        w.ue(0).ue(3).ue(0).ue(3).ue(1).ue(1);
        if sps.elaborate {
            w.flag(true).flag(true);
            for size in 0..4 {
                for matrix in 0..if size == 3 { 2 } else { 6 } {
                    if matrix == 1 {
                        w.flag(false).ue(1);
                        continue;
                    }
                    w.flag(true);
                    if size > 1 {
                        w.se(-3);
                    }
                    for _ in 0..64.min(1 << (4 + (size << 1))) {
                        w.se(2);
                    }
                }
            }
        } else {
            w.flag(false);
        }
        w.flag(false).flag(true);
        if sps.elaborate {
            w.flag(true).bits(7, 4).bits(7, 4).ue(0).ue(2).flag(true);
            // Three sets: explicit {-1,-3 | +2}; predicted by -1 keeping all
            // but one entry; predicted by +4 from that.
            w.ue(3);
            w.ue(2).ue(1).ue(0).flag(true).ue(1).flag(true);
            w.ue(1).flag(false);
            w.flag(true).flag(true).ue(0);
            w.flag(true).flag(false).flag(false).flag(true).flag(true);
            w.flag(true).flag(false).ue(3);
            w.flag(true).flag(true).flag(false).flag(true).flag(true);
            w.flag(true).ue(2);
            w.bits(5, 8).flag(true).bits(9, 8).flag(false);
        } else {
            w.flag(false).ue(0).flag(false);
        }
        w.flag(true).flag(true);
        w.flag(sps.vui.is_some());
        if let Some((primaries, transfer, matrix, full)) = sps.vui {
            w.flag(false).flag(false);
            w.flag(true).bits(5, 3).flag(full).flag(true);
            w.bits(u64::from(primaries), 8)
                .bits(u64::from(transfer), 8)
                .bits(u64::from(matrix), 8);
            w.bits(0, 8);
        }
        w.nal(&[0x42, 0x01])
    }

    pub fn vp9_key_frame(profile: u8, space: u8, full_range: bool, size: (u32, u32)) -> Vec<u8> {
        let mut w = Writer::default();
        w.bits(2, 2)
            .bits(u64::from(profile & 1), 1)
            .bits(u64::from(profile >> 1), 1);
        w.flag(false).flag(false).flag(true).flag(false);
        w.bits(0x49_8342, 24);
        if profile >= 2 {
            w.flag(false);
        }
        w.bits(u64::from(space), 3).flag(full_range);
        w.bits(u64::from(size.0 - 1), 16)
            .bits(u64::from(size.1 - 1), 16);
        w.bits(0, 16);
        w.bytes.clone()
    }

    /// Split a generated Annex-B fixture at its access unit delimiters.
    pub fn access_units(data: &[u8], hevc: bool) -> Vec<&[u8]> {
        let delimiter: &[u8] = if hevc {
            &[0, 0, 0, 1, 0x46]
        } else {
            &[0, 0, 0, 1, 0x09]
        };
        let mut starts: Vec<_> = (0..data.len())
            .filter(|&at| data[at..].starts_with(delimiter))
            .collect();
        starts.push(data.len());
        starts
            .windows(2)
            .map(|pair| &data[pair[0]..pair[1]])
            .collect()
    }

    pub const H264: &[u8] = include_bytes!("../../native_video/decoder/codecs/h264-320x180.h264");
    pub const H264_EXACT: &[u8] =
        include_bytes!("../../native_video/decoder/codecs/h264-256x192.h264");
    pub const H265: &[u8] = include_bytes!("../../native_video/decoder/codecs/h265-320x180.h265");
    pub const H265_PQ: &[u8] =
        include_bytes!("../../native_video/decoder/codecs/h265-pq-320x180.h265");
    pub const VP9: &[u8] = include_bytes!("../../native_video/decoder/codecs/vp9-320x180.ivf");

    #[test]
    fn videotoolbox_hevc_is_a_self_contained_sdr_keyframe() -> Result<()> {
        // M4 VideoToolbox output from CaptureHEVCTests.testSyntheticFramesThroughHardware,
        // first packet only (flat synthetic NV12, no screen capture).
        let frame = include_bytes!("../../native_video/decoder/codecs/videotoolbox-1280x720.h265");
        let unit = h265_access_unit(frame)?;
        assert!(unit.random_access && unit.parameter_sets);
        let (size, color) = h265_format(frame)?;
        assert_eq!(size, (1280, 720));
        assert!(color != VideoColor::Hdr);
        Ok(())
    }

    #[test]
    fn encoder_output_is_read_like_the_encoder_wrote_it() -> Result<()> {
        // libx264 High with cropping and BT.709, then Baseline without VUI.
        let (size, color) = h264_format(access_units(H264, false)[0])?;
        assert_eq!(size, (320, 180));
        assert!(color == VideoColor::Unspecified);
        assert_eq!(h264_format(H264_EXACT)?.0, (256, 192));
        // libx265 Main, then Main 10 with BT.2020 PQ.
        let (size, color) = h265_format(access_units(H265, true)[0])?;
        assert_eq!(size, (320, 180));
        assert!(color == VideoColor::Unspecified);
        let (size, color) = h265_format(H265_PQ)?;
        assert_eq!(size, (320, 180));
        assert!(color == VideoColor::Hdr);
        // libvpx profile 0: a key frame, then an inter frame.
        let (size, color) = vp9_key_format(&VP9[44..])?.context("key frame")?;
        assert_eq!(size, (320, 180));
        assert!(color == VideoColor::Unspecified);
        let key_len = u32::from_le_bytes(VP9[32..36].try_into()?) as usize;
        assert!(vp9_key_format(&VP9[44 + key_len + 12..])?.is_none());
        // Delta units carry no sequence to read.
        assert!(h264_format(access_units(H264, false)[1]).is_err());
        assert!(h265_format(access_units(H265, true)[1]).is_err());
        for (stream, hevc) in [(H264, false), (H265, true)] {
            let units = access_units(stream, hevc);
            assert_eq!(units.len(), 2);
            let classify = if hevc {
                h265_access_unit
            } else {
                h264_access_unit
            };
            let key = classify(units[0])?;
            assert!(key.random_access && key.parameter_sets);
            let delta = classify(units[1])?;
            assert!(!delta.random_access && !delta.parameter_sets);
        }
        Ok(())
    }

    #[test]
    fn annex_b_splitting_handles_both_start_codes_and_padding() -> Result<()> {
        let data = [
            0, 0, 0, 1, 0x67, 9, 0, 0, 1, 0x68, 8, 0, 0, 0, 0, 1, 0x65, 7, 0, 0,
        ];
        assert_eq!(
            annex_b_nals(&data)?,
            [&[0x67, 9][..], &[0x68, 8][..], &[0x65, 7][..]]
        );
        // Length-prefixed, unframed, and empty units are refused.
        assert!(annex_b_nals(&[0, 0, 0, 5, 0x65, 1, 2, 3, 4]).is_err());
        assert!(annex_b_nals(&[0x65, 0, 0, 1, 0x65]).is_err());
        assert!(annex_b_nals(&[0, 0, 1, 0, 0, 1, 0x65]).is_err());
        assert!(annex_b_nals(&[0, 0, 1]).is_err());
        assert!(annex_b_nals(&[]).is_err());
        Ok(())
    }

    #[test]
    fn exp_golomb_and_emulation_prevention_round_trip() -> Result<()> {
        let mut w = Writer::default();
        for value in [0, 1, 2, 7, 255, 65_535, u32::MAX - 1] {
            w.ue(value);
        }
        for value in [0, 1, -1, 2, -32_768] {
            w.se(value);
        }
        // A run of zeros forces emulation prevention bytes into the NAL.
        w.bits(0, 40).bits(0x0000_0301, 32);
        let nal = w.nal(&[0x67]);
        assert!(nal.windows(3).any(|bytes| bytes == [0, 0, 3]));
        let data = rbsp(&nal[1..]);
        let mut bits = Bits::new(&data);
        for value in [0, 1, 2, 7, 255, 65_535, u32::MAX - 1] {
            assert_eq!(bits.ue()?, value);
        }
        for value in [0, 1, -1, 2, -32_768] {
            assert_eq!(bits.se()?, value);
        }
        assert_eq!(bits.bits(32)?, 0);
        assert_eq!(bits.bits(8)?, 0);
        assert_eq!(bits.bits(32)?, 0x0000_0301);
        assert!(bits.bit()?);
        assert!(bits.skip(64).is_err());
        assert!(Bits::new(&[0; 8]).ue().is_err());
        Ok(())
    }

    #[test]
    fn h264_sequence_reports_cropped_size_and_colour() -> Result<()> {
        // 1080p High with a scaling list and BT.709; baseline 320x180 without VUI.
        let high = h264_sps_nal(100, (120, 68), [0, 0, 0, 4], Some((1, 1, 1, false)), 0);
        let (size, color) = h264_format(&annex_b(&[&high, &[0x68, 0x80], &[0x65, 0x88]]))?;
        assert_eq!(size, (1920, 1080));
        assert!(color == VideoColor::Unspecified);
        let baseline = h264_sps_nal(66, (20, 12), [0, 0, 0, 6], None, 0);
        assert_eq!(h264_format(&annex_b(&[&baseline]))?.0, (320, 180));
        let bt601 = h264_sps_nal(66, (40, 30), [0; 4], Some((6, 6, 6, false)), 0);
        assert_eq!(h264_format(&annex_b(&[&bt601]))?.0, (640, 480));
        Ok(())
    }

    #[test]
    fn h264_sequences_the_decoder_cannot_show_are_refused() {
        let refused = [
            // 10-bit, full range, BT.2020 PQ, a moved origin, oversized.
            h264_sps_nal(100, (40, 30), [0; 4], None, 2),
            h264_sps_nal(66, (40, 30), [0; 4], Some((1, 1, 1, true)), 0),
            h264_sps_nal(66, (40, 30), [0; 4], Some((9, 16, 9, false)), 0),
            h264_sps_nal(66, (40, 30), [2, 0, 0, 0], None, 0),
            h264_sps_nal(66, (40, 30), [0, 0, 2, 0], None, 0),
            h264_sps_nal(66, (256, 136), [0; 4], None, 0),
        ];
        for sps in &refused {
            assert!(h264_format(&annex_b(&[sps])).is_err());
        }
        let valid = h264_sps_nal(100, (120, 68), [0, 0, 0, 4], Some((1, 1, 1, false)), 0);
        for length in 1..valid.len() - 1 {
            assert!(h264_sps(&valid[..length]).is_err(), "truncated at {length}");
        }
        assert!(h264_format(&annex_b(&[&[0x68, 0x80], &[0x65, 0x88]])).is_err());
    }

    #[test]
    fn h265_sequence_reports_window_size_and_signal_class() -> Result<()> {
        let mut sps = H265Sps {
            size: (1920, 1088),
            window: [0, 0, 0, 4],
            depth: 0,
            vui: Some((1, 1, 1, false)),
            elaborate: false,
        };
        let (size, color) = h265_format(&annex_b(&[&[0x40, 1, 0x0c], &h265_sps_nal(&sps)]))?;
        assert_eq!(size, (1920, 1080));
        assert!(color == VideoColor::Unspecified);
        // The VUI is only reachable past every optional structure before it.
        sps.elaborate = true;
        assert_eq!(
            h265_format(&annex_b(&[&h265_sps_nal(&sps)]))?.0,
            (1920, 1080)
        );
        sps.depth = 2;
        sps.vui = Some((9, 16, 9, false));
        let (size, color) = h265_format(&annex_b(&[&h265_sps_nal(&sps)]))?;
        assert_eq!(size, (1920, 1080));
        assert!(color == VideoColor::Hdr);
        sps.vui = None;
        sps.depth = 0;
        sps.elaborate = false;
        sps.size = (3840, 2160);
        sps.window = [0; 4];
        assert_eq!(
            h265_format(&annex_b(&[&h265_sps_nal(&sps)]))?.0,
            (3840, 2160)
        );
        Ok(())
    }

    #[test]
    fn h265_sequences_the_decoder_cannot_show_are_refused() {
        let base = |depth, vui, window| H265Sps {
            size: (1280, 720),
            window,
            depth,
            vui,
            elaborate: true,
        };
        let refused = [
            // 10-bit without PQ, 10-bit HLG, PQ in 8 bits, full-range PQ,
            // 12-bit, full-range SDR, a moved origin.
            base(2, None, [0; 4]),
            base(2, Some((9, 18, 9, false)), [0; 4]),
            base(0, Some((9, 16, 9, false)), [0; 4]),
            base(2, Some((9, 16, 9, true)), [0; 4]),
            base(4, Some((9, 16, 9, false)), [0; 4]),
            base(0, Some((1, 1, 1, true)), [0; 4]),
            base(0, None, [0, 0, 1, 0]),
        ];
        for sps in &refused {
            assert!(h265_format(&annex_b(&[&h265_sps_nal(sps)])).is_err());
        }
        let valid = h265_sps_nal(&base(0, Some((1, 1, 1, false)), [0; 4]));
        for length in 2..valid.len() - 2 {
            assert!(h265_sps(&valid[..length]).is_err(), "truncated at {length}");
        }
        // An enhancement-layer parameter set is not the base sequence.
        let mut layered = valid.clone();
        layered[1] = 0x09;
        assert!(h265_format(&annex_b(&[&layered])).is_err());
    }

    #[test]
    fn predicted_reference_sets_follow_the_derivation() -> Result<()> {
        // {-1,-3 | +2} shifted by -1 without the -3 entry: {-1 (the step),
        // -2 | +1}. Shifted by +4 without the +1 entry: {| +4, +3, +2}.
        let mut w = Writer::default();
        w.ue(2)
            .ue(1)
            .ue(0)
            .flag(true)
            .ue(1)
            .flag(true)
            .ue(1)
            .flag(false);
        w.flag(true).flag(true).ue(0);
        w.flag(true).flag(false).flag(false).flag(true).flag(true);
        w.flag(true).flag(false).ue(3);
        w.flag(true).flag(true).flag(false).flag(false).flag(true);
        let bytes = w.bits(0, 8).bytes.clone();
        let mut bits = Bits::new(&bytes);
        let mut sets = Vec::new();
        for _ in 0..3 {
            let set = h265_short_term_set(&mut bits, &sets)?;
            sets.push(set);
        }
        assert_eq!(
            (&sets[0].negative, &sets[0].positive),
            (&vec![-1, -3], &vec![2])
        );
        assert_eq!(
            (&sets[1].negative, &sets[1].positive),
            (&vec![-1, -2], &vec![1])
        );
        assert_eq!(
            (&sets[2].negative, &sets[2].positive),
            (&vec![], &vec![2, 3, 4])
        );
        Ok(())
    }

    #[test]
    fn access_units_are_classified_by_their_nal_units() -> Result<()> {
        let key = annex_b(&[
            &[0x09, 0x10],
            &[0x67, 1],
            &[0x68, 1],
            &[0x06, 1],
            &[0x65, 1],
        ]);
        assert_eq!(
            h264_access_unit(&key)?,
            AccessUnit {
                random_access: true,
                parameter_sets: true
            }
        );
        let bare = h264_access_unit(&annex_b(&[&[0x65, 1]]))?;
        assert!(bare.random_access && !bare.parameter_sets);
        let delta = h264_access_unit(&annex_b(&[&[0x41, 1]]))?;
        assert!(!delta.random_access && !delta.parameter_sets);
        // No picture, mixed pictures, a forbidden bit.
        assert!(h264_access_unit(&annex_b(&[&[0x67, 1], &[0x68, 1]])).is_err());
        assert!(h264_access_unit(&annex_b(&[&[0x65, 1], &[0x41, 1]])).is_err());
        assert!(h264_access_unit(&annex_b(&[&[0xe5, 1]])).is_err());

        let (vps, sps, pps) = ([0x40, 1, 0], [0x42, 1, 0], [0x44, 1, 0]);
        for irap in [0x26, 0x28, 0x2a] {
            let unit = h265_access_unit(&annex_b(&[&vps, &sps, &pps, &[irap, 1, 0]]))?;
            assert!(unit.random_access && unit.parameter_sets);
        }
        let unit = h265_access_unit(&annex_b(&[&sps, &pps, &[0x26, 1, 0]]))?;
        assert!(unit.random_access && !unit.parameter_sets);
        let unit = h265_access_unit(&annex_b(&[&[0x02, 1, 0]]))?;
        assert!(!unit.random_access);
        // Layer 1 parameter sets do not complete the base layer.
        let unit = h265_access_unit(&annex_b(&[&vps, &[0x42, 9, 0], &pps, &[0x26, 1, 0]]))?;
        assert!(!unit.parameter_sets);
        assert!(h265_access_unit(&annex_b(&[&vps, &sps, &pps])).is_err());
        assert!(h265_access_unit(&annex_b(&[&[0x26, 1, 0], &[0x02, 1, 0]])).is_err());
        assert!(h265_access_unit(&annex_b(&[&[0x26, 0, 0]])).is_err());
        assert!(h265_access_unit(&annex_b(&[&[0x26]])).is_err());
        Ok(())
    }

    #[test]
    fn vp9_key_frames_report_size_and_other_frames_do_not() -> Result<()> {
        let key = vp9_key_frame(0, 2, false, (1280, 720));
        let (size, color) = vp9_key_format(&key)?.context("key frame")?;
        assert_eq!(size, (1280, 720));
        assert!(color == VideoColor::Unspecified);
        // Inter frame, then show_existing_frame.
        assert!(vp9_key_format(&[0x86, 0, 0])?.is_none());
        assert!(vp9_key_format(&[0x88, 0, 0])?.is_none());
        // Wrong marker, wrong sync code, 10-bit, 4:4:4, BT.2020, full range.
        assert!(vp9_key_format(&[0x42, 0, 0]).is_err());
        let mut broken = key.clone();
        broken[2] ^= 1;
        assert!(vp9_key_format(&broken).is_err());
        assert!(vp9_key_format(&vp9_key_frame(2, 2, false, (1280, 720))).is_err());
        assert!(vp9_key_format(&vp9_key_frame(1, 2, false, (1280, 720))).is_err());
        assert!(vp9_key_format(&vp9_key_frame(0, 5, false, (1280, 720))).is_err());
        assert!(vp9_key_format(&vp9_key_frame(0, 2, true, (1280, 720))).is_err());
        assert!(vp9_key_format(&vp9_key_frame(0, 2, false, (4096, 2160))).is_err());
        for length in 0..9 {
            assert!(
                vp9_key_format(&key[..length]).is_err(),
                "truncated at {length}"
            );
        }
        Ok(())
    }
}
