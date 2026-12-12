//! The window and tray icon: the v2 brand mark (`assets/pwa/icon-192.png`,
//! drawn from `assets/icon.svg`), scaled to the size asked for (rc.3 F-17).

const BRAND_PNG: &[u8] = include_bytes!("../../assets/pwa/icon-192.png");

/// The brand mark as straight RGBA, `size` × `size`.
pub fn render_noise_icon_rgba(size: u32) -> Vec<u8> {
    let size = size.max(1);
    match image::load_from_memory_with_format(BRAND_PNG, image::ImageFormat::Png) {
        Ok(mark) => image::imageops::resize(&mark.to_rgba8(), size, size, image::imageops::FilterType::Lanczos3).into_raw(),
        // The asset is built in; this cannot fail at run time. A plain brand
        // square keeps the window and tray usable all the same.
        Err(_) => [0xff, 0xb5, 0x62, 0xff].repeat((size * size) as usize),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_brand_mark_scales_to_any_icon_size() {
        for size in [16, 32, 64] {
            let rgba = render_noise_icon_rgba(size);
            assert_eq!(rgba.len(), (size * size * 4) as usize);
            assert_eq!(rgba[3], 0, "transparent rounded corner");
            let mid = ((size / 2 * size + size / 4) * 4) as usize;
            assert_eq!(rgba[mid + 3], 255, "opaque mark");
        }
    }
}
