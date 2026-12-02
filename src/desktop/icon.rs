//! Pure-Rust RGBA icon rasterizer matching Noise's amber rounded-square brand mark.
//! Zero extra image-decoding dependencies; feeds both the Tao window icon and Tray icon.

pub fn render_noise_icon_rgba(size: u32) -> Vec<u8> {
    let mut out = vec![0u8; (size * size * 4) as usize];
    let s = size as f32;
    let radius = s * 0.22;

    // Warm Noise amber (#f5b873) with crisp dark waveform glyph (#141518).
    let (bg_r, bg_g, bg_b) = (0xf5u8, 0xb8u8, 0x73u8);
    let (fg_r, fg_g, fg_b) = (0x14u8, 0x15u8, 0x18u8);

    // Three stylized angled soundwave/N bars in normalized [0, 1] coordinates.
    let bars: &[(f32, f32, f32, f32)] = &[
        // (cx, cy, half_w, half_h)
        (0.29, 0.52, 0.085, 0.24),
        (0.50, 0.48, 0.085, 0.30),
        (0.71, 0.54, 0.085, 0.22),
    ];

    for y in 0..size {
        for x in 0..size {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;

            // Signed distance to rounded rectangle [0, s] x [0, s]
            let qx = (px - s * 0.5).abs() - (s * 0.5 - radius);
            let qy = (py - s * 0.5).abs() - (s * 0.5 - radius);
            let dist = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
            let bg_alpha = (0.5 - dist).clamp(0.0, 1.0);
            if bg_alpha <= 0.0 {
                continue;
            }

            let nx = px / s;
            let ny = py / s;
            let mut fg_cov = 0.0f32;
            for &(cx, cy, hw, hh) in bars {
                // Slight forward slant matching the Noise wordmark energy
                let slant = (ny - 0.5) * 0.12;
                let dx = (nx - cx + slant).abs() - hw;
                let dy = (ny - cy).abs() - hh;
                let pill_r = hw * 0.85;
                let bx = dx + pill_r;
                let by = dy + pill_r;
                let bdist = (bx.max(0.0).hypot(by.max(0.0)) + bx.max(by).min(0.0) - pill_r) * s;
                let cov = (0.5 - bdist).clamp(0.0, 1.0);
                if cov > fg_cov {
                    fg_cov = cov;
                }
            }

            let r = (bg_r as f32 * (1.0 - fg_cov) + fg_r as f32 * fg_cov).round() as u8;
            let g = (bg_g as f32 * (1.0 - fg_cov) + fg_g as f32 * fg_cov).round() as u8;
            let b = (bg_b as f32 * (1.0 - fg_cov) + fg_b as f32 * fg_cov).round() as u8;
            let a = (bg_alpha * 255.0).round() as u8;

            let idx = ((y * size + x) * 4) as usize;
            out[idx] = r;
            out[idx + 1] = g;
            out[idx + 2] = b;
            out[idx + 3] = a;
        }
    }
    out
}
