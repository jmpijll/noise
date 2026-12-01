//! Compare the GPU-converted RGB with a CPU reference for the *received*
//! HDR signal. Source-patch fidelity is scored independently on both outputs.
use noise_relay::native_video::decoder::{
    HdrSamples,
    hdr::{REFERENCE_WHITE_NITS, encode8, pq_to_nits, tone_curve},
};
use serde::Serialize;

pub(super) struct ColorFrame {
    id: u32,
    codes: [[u16; 3]; 6],
}

impl ColorFrame {
    pub(super) fn new(id: u32, samples: &HdrSamples) -> Self {
        let codes = match samples.sdr_rgb {
            Some(rgb) => rgb.map(|p| p.map(u16::from)),
            None => std::array::from_fn(|i| {
                let [cb, cr] = samples.patch_chroma[i];
                [samples.patches[i], cb, cr]
            }),
        };
        Self { id, codes }
    }
}

fn pq_rgb([y, cb, cr]: [u16; 3]) -> [f64; 3] {
    let y = ((f64::from(y) - 64.0) / 876.0).clamp(0.0, 1.0);
    let cb = (f64::from(cb) - 512.0) / 896.0;
    let cr = (f64::from(cr) - 512.0) / 896.0;
    [
        y + 1.4746 * cr,
        y - 0.16455313 * cb - 0.57135313 * cr,
        y + 1.8814 * cb,
    ]
    .map(|code| code.clamp(0.0, 1.0))
}

fn reference_rgb(yuv: [u16; 3]) -> [u8; 3] {
    let [r, g, b] = pq_rgb(yuv).map(|code| pq_to_nits(code) / REFERENCE_WHITE_NITS);
    let linear = [
        1.660491 * r - 0.5876411 * g - 0.0728499 * b,
        -0.1245505 * r + 1.1328999 * g - 0.0083494 * b,
        -0.0181508 * r - 0.1005789 * g + 1.1187297 * b,
    ]
    .map(|v| v.max(0.0));
    let luma = linear[0] * 0.2126 + linear[1] * 0.7152 + linear[2] * 0.0722;
    if luma == 0.0 {
        return [0; 3];
    }
    let scaled = linear.map(|v| v * tone_curve(luma) / luma);
    let peak = scaled.into_iter().fold(1.0, f64::max);
    scaled.map(|v| encode8(v / peak))
}

#[derive(Default, Serialize)]
pub(super) struct Comparison {
    track: u8,
    hdr_frames_with_valid_id: usize,
    sdr_frames_with_valid_id: usize,
    decoded_chroma_error_p95_per_patch: Option<[u16; 6]>,
    sdr_rgb_spread_p95_per_patch: Option<[u16; 6]>,
    matched_source_frames: usize,
    rgb_patches_compared: usize,
    max_rgb_code_difference: u16,
    patches_outside_one_code: usize,
    pub passed: bool,
}

// Summarize the six fixed patch centres from every ID-checked readback on
// that viewer, including pictures whose peer missed the corresponding frame.
fn patch_p95(frames: &[ColorFrame], measure: fn([u16; 3]) -> u16) -> Option<[u16; 6]> {
    let index = (frames.len() * 95).div_ceil(100).checked_sub(1)?;
    let mut errors = Vec::with_capacity(frames.len());
    Some(std::array::from_fn(|patch| {
        errors.clear();
        errors.extend(frames.iter().map(|frame| measure(frame.codes[patch])));
        *errors.select_nth_unstable(index).1
    }))
}

pub(super) fn compare(track: u8, hdr: &[ColorFrame], sdr: &[ColorFrame]) -> Comparison {
    let mut result = Comparison {
        track,
        hdr_frames_with_valid_id: hdr.len(),
        sdr_frames_with_valid_id: sdr.len(),
        decoded_chroma_error_p95_per_patch: patch_p95(hdr, |[_, cb, cr]| {
            cb.abs_diff(512).max(cr.abs_diff(512))
        }),
        sdr_rgb_spread_p95_per_patch: patch_p95(sdr, |[r, g, b]| r.max(g).max(b) - r.min(g).min(b)),
        ..Default::default()
    };
    let mut hdr = hdr.iter().peekable();
    for sdr in sdr {
        while hdr.next_if(|f| f.id < sdr.id).is_some() {}
        let Some(pq) = hdr.next_if(|f| f.id == sdr.id) else {
            continue;
        };
        result.matched_source_frames += 1;
        for (yuv, rgb) in pq.codes.into_iter().zip(sdr.codes) {
            let delta = reference_rgb(yuv)
                .into_iter()
                .zip(rgb)
                .map(|(target, got)| got.abs_diff(u16::from(target)))
                .max()
                .unwrap_or(0);
            result.rgb_patches_compared += 1;
            result.max_rgb_code_difference = result.max_rgb_code_difference.max(delta);
            result.patches_outside_one_code += usize::from(delta > 1);
        }
    }
    result.passed = result.matched_source_frames >= 2 && result.patches_outside_one_code == 0;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compares_only_matching_checked_frame_ids() {
        let yuv = |id| ColorFrame {
            id,
            codes: [[119, 512, 512]; 6],
        };
        let rgb = |id, gray| ColorFrame {
            id,
            codes: [[gray; 3]; 6],
        };
        let result = compare(
            21,
            &[yuv(2), yuv(3), yuv(5)],
            &[rgb(1, 0), rgb(2, 10), rgb(4, 0), rgb(5, 10)],
        );
        assert!(result.passed);
        assert_eq!(result.rgb_patches_compared, 12);
        assert_eq!(result.hdr_frames_with_valid_id, 3);
        assert_eq!(result.sdr_frames_with_valid_id, 4);
        assert_eq!(result.decoded_chroma_error_p95_per_patch, Some([0; 6]));
        assert_eq!(result.sdr_rgb_spread_p95_per_patch, Some([0; 6]));
        assert!(!compare(21, &[yuv(2), yuv(3)], &[rgb(2, 0), rgb(3, 10)]).passed);
    }
}

#[cfg(feature = "windows-capture")]
#[derive(Serialize)]
pub(super) struct BackbufferComparison {
    pub(super) track: u8,
    matched_frames: usize,
    patches_compared: usize,
    max_code_difference: u16,
    pub(super) passed: bool,
}

#[cfg(feature = "windows-capture")]
pub(super) fn compare_backbuffer(
    slot: &noise_relay::native_video::decoder::SlotReport,
    source: &[ColorFrame],
    pq: bool,
) -> BackbufferComparison {
    let mut matched_frames = 0;
    let mut max_code_difference = 0;
    for event in &slot.events {
        let (Some(patches), Ok(idx)) = (
            event.patch_rgb,
            source.binary_search_by_key(&u32::from(event.marker_id), |f| f.id),
        ) else {
            continue;
        };
        matched_frames += 1;
        for (codes, got) in source[idx].codes.into_iter().zip(patches) {
            let expected = if pq {
                pq_rgb(codes).map(|v| (v * 1023.0).round() as u16)
            } else {
                reference_rgb(codes).map(u16::from)
            };
            for (a, b) in expected.into_iter().zip(got) {
                max_code_difference = max_code_difference.max(a.abs_diff(b));
            }
        }
    }
    BackbufferComparison {
        track: slot.track,
        matched_frames,
        patches_compared: matched_frames * 6,
        max_code_difference,
        passed: matched_frames >= 2 && max_code_difference <= 1,
    }
}
