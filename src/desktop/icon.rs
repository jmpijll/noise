//! The window and tray icon: the v2 brand mark (`assets/pwa/icon-192.png`,
//! drawn from `assets/icon.svg`), scaled to the size asked for (rc.3 F-17).

const BRAND_PNG: &[u8] = include_bytes!("../../assets/pwa/icon-192.png");

/// Raw PNG bytes for the v2 brand mark (used for Windows toast attribution).
pub fn brand_png_bytes() -> &'static [u8] {
    BRAND_PNG
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Voice {
    #[default]
    Idle,
    Live,
    Muted,
    Deafened,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrayStatus {
    pub voice: Voice,
    pub sharing: bool,
    pub unread: bool,
}

impl TrayStatus {
    // Keep the 32px base cached for push-to-talk transitions. The 2px strokes
    // in the lower-right badge survive scaling to a 16px notification area.
    pub fn rgba(self) -> Vec<u8> {
        static BASE: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| render_noise_icon_rgba(32));
        let mut pixels = BASE.clone();
        let ink = [9, 9, 10, 255];
        let mut dot = |cx: i32, cy: i32, radius: i32, colour: [u8; 4]| {
            for y in 0..32 {
                for x in 0..32 {
                    let d = (x - cx).pow(2) + (y - cy).pow(2);
                    if d <= radius * radius {
                        let at = ((32 * y + x) * 4) as usize;
                        let fill = if d <= (radius - 2).pow(2) { colour } else { ink };
                        pixels[at..at + 4].copy_from_slice(&fill);
                    }
                }
            }
        };
        if self.unread {
            dot(5, 5, 6, [255, 255, 255, 255]);
        }
        if self.sharing {
            dot(25, 6, 7, [242, 95, 92, 255]);
        }
        let glyph = match self.voice {
            Voice::Idle => return pixels,
            Voice::Live => [12, 12, 45, 33, 30, 12, 30], // microphone
            Voice::Muted => [0, 33, 18, 12, 18, 33, 0], // cross
            // W163 / N05: orange with two vertical bars for deafened so it
            // never collides with W54's plain headphones for Listen only.
            Voice::Deafened => [0, 18, 18, 18, 18, 18, 0], // two vertical bars
        };
        dot(22, 22, 10, match self.voice {
            Voice::Live => [62, 207, 142, 255],
            Voice::Muted => [242, 95, 92, 255],
            Voice::Deafened => [245, 158, 11, 255], // W163 orange
            Voice::Idle => unreachable!(),
        });
        for (row, bits) in glyph.into_iter().enumerate() {
            for x in 0..12 {
                if bits & (1 << (x / 2)) != 0 {
                    for y in 0..2 {
                        let at = ((16 + row * 2 + y) * 32 + 17 + x) * 4;
                        pixels[at..at + 4].copy_from_slice(&ink);
                    }
                }
            }
        }
        pixels
    }
}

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
    fn voice_share_and_unread_marks_are_independent() {
        let mut images = std::collections::HashSet::new();
        for voice in [Voice::Idle, Voice::Live, Voice::Muted, Voice::Deafened] {
            for sharing in [false, true] {
                for unread in [false, true] {
                    let status = TrayStatus { voice, sharing, unread };
                    assert!(images.insert(status.rgba()), "{status:?}");
                }
            }
        }
        assert_eq!(TrayStatus::default().rgba(), render_noise_icon_rgba(32));
    }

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
