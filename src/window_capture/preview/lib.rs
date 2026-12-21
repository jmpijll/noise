//! Local share preview conversion and bounded JPEG encoding. Keep this small
//! hot path optimized even in development builds of the Windows client.

use base64::Engine;

pub const MAX_PREVIEW_CHARS: usize = 360_000;
const QUALITY: [u8; 3] = [76, 60, 40];

pub fn preview_rgba_jpeg_into(
    rgba: Vec<u8>,
    (w, h): (u32, u32),
    out: &mut Vec<u8>,
) -> Option<String> {
    let img = image::RgbaImage::from_raw(w, h, rgba)?;
    let rgb = image::DynamicImage::ImageRgba8(img).into_rgb8();
    encode(rgb.as_raw(), w, h, out)
}

pub fn preview_jpeg_into(
    bgra: &[u8],
    stride: usize,
    (w, h): (u32, u32),
    rgb: &mut Vec<u8>,
    out: &mut Vec<u8>,
) -> Option<String> {
    let (wu, hu) = (w as usize, h as usize);
    let row_len = wu.checked_mul(4)?;
    let size = stride.checked_mul(hu.checked_sub(1)?)?.checked_add(row_len)?;
    if wu == 0 || stride < row_len || bgra.len() < size {
        return None;
    }
    rgb.clear();
    rgb.reserve(wu * hu * 3);
    for row in bgra.chunks(stride).take(hu) {
        for px in row[..row_len].chunks_exact(4) {
            rgb.extend_from_slice(&[px[2], px[1], px[0]]);
        }
    }
    encode(rgb, w, h, out)
}

fn encode(rgb: &[u8], w: u32, h: u32, out: &mut Vec<u8>) -> Option<String> {
    if w == 0 || h == 0 {
        return None;
    }
    for quality in QUALITY {
        out.clear();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut *out, quality)
            .encode(rgb, w, h, image::ExtendedColorType::Rgb8)
            .ok()?;
        let text = base64::engine::general_purpose::STANDARD.encode(&*out);
        if text.len() <= MAX_PREVIEW_CHARS && text.starts_with("/9j/") {
            return Some(text);
        }
    }
    None
}
