//! Fast, deterministic, CPU-generated full-resolution NV12 (limited-range BT.709)
//! synthetic scenes for in-process hardware encoding without an FFmpeg raw pipe.
//!
//! Each track builds a separately seeded high-detail background and moving
//! foreground sprites once during initialization, then composes each frame into
//! a preallocated NV12 buffer via wrapped row copies before stamping the exact
//! 32-cell checked marker strip recovered by `clocked::decode_marker`.

use crate::{ffmpeg::SourceCadence, ivf::percentile_u64};
use anyhow::{Result, ensure};
use std::{
    sync::mpsc::sync_channel,
    thread,
    time::{Duration, Instant},
};

const MARKER_BASE_WIDTH: usize = 640;
const MARKER_BASE_HEIGHT: usize = 360;
const MARKER_BASE_CELL: usize = 16;
const MARKER_CELLS: usize = 32;

pub fn baseline(width: usize, height: usize, fps: u32, seconds: u32) -> Result<()> {
    ensure!(
        (1..=120).contains(&fps) && (1..=120).contains(&seconds),
        "invalid baseline fps or duration"
    );
    let _timer = crate::pipeline::TimerResolution::acquire()?;
    let a = NativeScene::new(1, width, height)?;
    let b = NativeScene::new(2, width, height)?;
    let start = Instant::now() + Duration::from_millis(120);
    let sample = |scene: NativeScene| {
        scene.capture(start, fps, fps * seconds, |_, _, _, pixels| {
            std::hint::black_box(pixels);
            Ok(())
        })
    };
    let tracks: [SourceCadence; 2] = thread::scope(|scope| -> Result<_> {
        let worker = scope.spawn(|| sample(a));
        let second = sample(b)?;
        Ok([
            worker
                .join()
                .map_err(|_| anyhow::anyhow!("source A panicked"))??,
            second,
        ])
    })?;
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "scope":"two paced full-resolution synthetic NV12 sources with no media sessions",
            "width":width, "height":height, "fps":fps, "seconds":seconds, "tracks":tracks,
        }))?
    );
    Ok(())
}

const MIN_WIDTH: usize = 64;
const MIN_HEIGHT: usize = 36;
const MAX_WIDTH: usize = 4096;
const MAX_HEIGHT: usize = 2160;

// ITU-R BT.709 limited-range (studio swing) 8-bit bounds.
const LUMA_MIN: u8 = 16;
const LUMA_MAX: u8 = 235;
const CHROMA_MIN: u8 = 16;
const CHROMA_MAX: u8 = 240;
const CHROMA_NEUTRAL: u8 = 128;

// Binary marker luma levels matching `clocked.rs` (well inside 16..=235).
const MARKER_ZERO_Y: u8 = 32;
const MARKER_ONE_Y: u8 = 224;

const TRACK1_PALETTE: [(u8, u8, u8); 8] = [
    (24, 58, 122),  // deep navy
    (28, 148, 142), // teal
    (224, 152, 42), // amber
    (196, 56, 74),  // crimson
    (46, 162, 92),  // emerald
    (128, 72, 186), // violet
    (68, 92, 118),  // slate
    (212, 188, 64), // gold
];

const TRACK2_BARS: [(u8, u8, u8); 7] = [
    (216, 216, 216), // near-white
    (214, 206, 36),  // yellow
    (36, 204, 212),  // cyan
    (44, 188, 64),   // green
    (198, 52, 194),  // magenta
    (208, 44, 48),   // red
    (44, 68, 214),   // blue
];

#[derive(Clone, Copy)]
struct SpriteSpec {
    base_w: usize,
    base_h: usize,
    origin_num_x: usize,
    origin_num_y: usize,
    vel_step_x: i64,
    vel_step_y: i64,
    rgb: (u8, u8, u8),
    accent_rgb: (u8, u8, u8),
    seed: u64,
}

const TRACK1_SPRITES: [SpriteSpec; 4] = [
    SpriteSpec {
        base_w: 256,
        base_h: 144,
        origin_num_x: 2,
        origin_num_y: 4,
        vel_step_x: 3,
        vel_step_y: -2,
        rgb: (228, 92, 54),
        accent_rgb: (242, 236, 210),
        seed: 0x1a2b_3c4d_5e6f_7701,
    },
    SpriteSpec {
        base_w: 192,
        base_h: 192,
        origin_num_x: 11,
        origin_num_y: 3,
        vel_step_x: -5,
        vel_step_y: 3,
        rgb: (38, 196, 178),
        accent_rgb: (24, 34, 52),
        seed: 0x2b3c_4d5e_6f70_8802,
    },
    SpriteSpec {
        base_w: 320,
        base_h: 96,
        origin_num_x: 5,
        origin_num_y: 12,
        vel_step_x: 7,
        vel_step_y: 2,
        rgb: (232, 196, 48),
        accent_rgb: (46, 28, 86),
        seed: 0x3c4d_5e6f_7081_9903,
    },
    SpriteSpec {
        base_w: 160,
        base_h: 128,
        origin_num_x: 13,
        origin_num_y: 10,
        vel_step_x: -2,
        vel_step_y: -5,
        rgb: (168, 76, 224),
        accent_rgb: (236, 240, 244),
        seed: 0x4d5e_6f70_8192_aa04,
    },
];

const TRACK2_SPRITES: [SpriteSpec; 4] = [
    SpriteSpec {
        base_w: 224,
        base_h: 160,
        origin_num_x: 12,
        origin_num_y: 5,
        vel_step_x: -4,
        vel_step_y: 3,
        rgb: (52, 168, 234),
        accent_rgb: (244, 224, 96),
        seed: 0x8192_a3b4_c5d6_e711,
    },
    SpriteSpec {
        base_w: 288,
        base_h: 112,
        origin_num_x: 3,
        origin_num_y: 11,
        vel_step_x: 6,
        vel_step_y: -2,
        rgb: (218, 62, 138),
        accent_rgb: (28, 42, 48),
        seed: 0x92a3_b4c5_d6e7_f812,
    },
    SpriteSpec {
        base_w: 176,
        base_h: 176,
        origin_num_x: 9,
        origin_num_y: 8,
        vel_step_x: -3,
        vel_step_y: -7,
        rgb: (74, 212, 102),
        accent_rgb: (240, 240, 244),
        seed: 0xa3b4_c5d6_e7f8_0913,
    },
    SpriteSpec {
        base_w: 208,
        base_h: 128,
        origin_num_x: 6,
        origin_num_y: 2,
        vel_step_x: 5,
        vel_step_y: 4,
        rgb: (236, 134, 44),
        accent_rgb: (32, 36, 78),
        seed: 0xb4c5_d6e7_f809_1a14,
    },
];

struct Sprite {
    width: usize,
    height: usize,
    y: Vec<u8>,
    uv: Vec<u8>,
    origin_step_x: usize,
    origin_step_y: usize,
    vel_step_x: i64,
    vel_step_y: i64,
}

/// Preallocated, deterministic full-resolution NV12 (limited-range BT.709) scene
/// generator with two distinct track seeds, moving background and foreground
/// features, and the `clocked.rs` checked top-left binary frame marker.
pub struct NativeScene {
    track: u8,
    width: usize,
    height: usize,
    bg_y: Vec<u8>,
    bg_uv: Vec<u8>,
    sprites: Vec<Sprite>,
    frame: Vec<u8>,
    marker_cells: [(usize, usize); MARKER_CELLS],
    marker_width: usize,
    marker_height: usize,
    uv_marker_width: usize,
    uv_marker_height: usize,
}

impl NativeScene {
    pub(crate) fn exchange_surface(&mut self, spare: Vec<u8>) -> Vec<u8> {
        std::mem::replace(&mut self.frame, spare)
    }

    /// Drive the synthetic capture clock independently of the blocking driver
    /// call. A pair of reusable surfaces bounds the queue at one ready frame.
    pub fn capture(
        mut self,
        start: Instant,
        fps: u32,
        total: u32,
        mut encode: impl FnMut(u32, Instant, Duration, &[u8]) -> Result<()>,
    ) -> Result<SourceCadence> {
        ensure!(
            fps > 0 && total > 0,
            "capture needs a positive frame rate and frame count"
        );
        let mut spare = Some(vec![0; self.frame.len()]);
        thread::scope(|scope| {
            // Drop both channels before the scoped join, including on panic.
            let (outgoing, incoming) = sync_channel(1);
            let (recycle, recycled) = sync_channel(1);
            let renderer = thread::Builder::new()
                .name(format!("noise-scene-{}", self.track))
                .spawn_scoped(scope, move || {
                    for seq in 0..total {
                        let due = start
                            + Duration::from_nanos(u64::from(seq) * 1_000_000_000 / u64::from(fps));
                        thread::sleep(due.saturating_duration_since(Instant::now()));
                        let before = Instant::now();
                        self.render(seq);
                        let ready = Instant::now();
                        let Some(buffer) = spare.take().or_else(|| recycled.recv().ok()) else {
                            break;
                        };
                        let pixels = std::mem::replace(&mut self.frame, buffer);
                        if outgoing
                            .send((seq, ready, ready.duration_since(before), pixels))
                            .is_err()
                        {
                            break;
                        }
                    }
                })?;
            let result = (|| {
                let mut encoded = 0;
                let mut previous = None;
                let mut intervals = Vec::with_capacity(total.saturating_sub(1) as usize);
                let mut renders = Vec::with_capacity(total as usize);
                for (seq, ready, duration, pixels) in incoming.iter() {
                    if let Some(previous) = previous {
                        intervals.push(ready.duration_since(previous).as_micros() as u64);
                    }
                    previous = Some(ready);
                    renders.push(duration.as_micros() as u64);
                    encode(seq, ready, duration, &pixels)?;
                    let _ = recycle.send(pixels);
                    encoded += 1;
                }
                ensure!(encoded == total, "synthetic capture ended early");
                intervals.sort_unstable();
                renders.sort_unstable();
                Ok(SourceCadence {
                    frames: encoded,
                    frame_intervals: intervals.len(),
                    frame_interval_p99_us: percentile_u64(&intervals, 99),
                    frame_interval_max_us: intervals.last().copied(),
                    render_p95_us: percentile_u64(&renders, 95),
                    render_p99_us: percentile_u64(&renders, 99),
                })
            })();
            // An encode error releases a renderer waiting for a returned
            // surface or waiting to hand the next frame to its consumer.
            drop(incoming);
            drop(recycle);
            renderer
                .join()
                .map_err(|_| anyhow::anyhow!("synthetic renderer panicked"))?;
            result
        })
    }

    /// Allocate and prebuild the full-resolution Y/UV textures and sprites for
    /// `track` (`1` or `2`) at even NV12 dimensions `width × height`.
    pub fn new(track: u8, width: usize, height: usize) -> Result<Self> {
        ensure!(
            matches!(track, 1 | 2),
            "native scene track must be 1 or 2, got {track}"
        );
        ensure!(
            (MIN_WIDTH..=MAX_WIDTH).contains(&width) && width.is_multiple_of(2),
            "native scene width must be an even value in {MIN_WIDTH}..={MAX_WIDTH}, got {width}"
        );
        ensure!(
            (MIN_HEIGHT..=MAX_HEIGHT).contains(&height) && height.is_multiple_of(2),
            "native scene height must be an even value in {MIN_HEIGHT}..={MAX_HEIGHT}, got {height}"
        );

        let (bg_y, bg_uv) = build_background(track, width, height);
        let sprites = build_sprites(track, width, height);
        let frame = vec![0u8; width * height * 3 / 2];

        let mut marker_cells = [(0usize, 0usize); MARKER_CELLS];
        for (index, bounds) in marker_cells.iter_mut().enumerate() {
            let x0 = (index * MARKER_BASE_CELL * width) / MARKER_BASE_WIDTH;
            let x1 = ((index + 1) * MARKER_BASE_CELL * width) / MARKER_BASE_WIDTH;
            *bounds = (x0, x1);
        }
        let marker_width = marker_cells[MARKER_CELLS - 1].1;
        let marker_height = (MARKER_BASE_CELL * height)
            .div_ceil(MARKER_BASE_HEIGHT)
            .min(height);
        let uv_marker_width = marker_width.next_multiple_of(2).min(width);
        let uv_marker_height = marker_height.div_ceil(2).min(height / 2);

        Ok(Self {
            track,
            width,
            height,
            bg_y,
            bg_uv,
            sprites,
            frame,
            marker_cells,
            marker_width,
            marker_height,
            uv_marker_width,
            uv_marker_height,
        })
    }

    /// Deterministically compose NV12 frame `seq` into the internal buffer and
    /// return the packed Y + interleaved UV slice (`width * height * 3 / 2` bytes).
    ///
    /// Performs no heap allocations. The top-left marker carries `self.track`
    /// and the low 16 bits of `seq`, matching `clocked::decode_marker`.
    pub fn render(&mut self, seq: u32) -> &[u8] {
        let w = self.width;
        let h = self.height;
        let uv_h = h / 2;
        let y_len = w * h;

        let (scroll_x, scroll_y) = self.scroll_offset(seq);
        let (y_plane, uv_plane) = self.frame.split_at_mut(y_len);

        // 1. Wrapped background copy for Y and 4:2:0 UV (even offsets preserve UV alignment).
        let mut src_row = scroll_y;
        for dest in y_plane.chunks_exact_mut(w) {
            let src = &self.bg_y[src_row * w..(src_row + 1) * w];
            copy_wrapped_row(dest, src, scroll_x);
            src_row += 1;
            if src_row == h {
                src_row = 0;
            }
        }

        let mut src_uv_row = scroll_y / 2;
        for dest in uv_plane.chunks_exact_mut(w) {
            let src = &self.bg_uv[src_uv_row * w..(src_uv_row + 1) * w];
            copy_wrapped_row(dest, src, scroll_x);
            src_uv_row += 1;
            if src_uv_row == uv_h {
                src_uv_row = 0;
            }
        }

        // 2. Independently moving textured foreground features (non-uniform motion field).
        for sprite in &self.sprites {
            let span_steps_x = (w - sprite.width) / 2;
            let span_steps_y = (h - sprite.height) / 2;
            let x = bounce_even_coord(sprite.origin_step_x, sprite.vel_step_x, seq, span_steps_x);
            let y = bounce_even_coord(sprite.origin_step_y, sprite.vel_step_y, seq, span_steps_y);

            for (sy, src_y) in sprite.y.chunks_exact(sprite.width).enumerate() {
                let dst = (y + sy) * w + x;
                y_plane[dst..dst + sprite.width].copy_from_slice(src_y);
            }
            let uv_y0 = y / 2;
            for (sy, src_uv) in sprite.uv.chunks_exact(sprite.width).enumerate() {
                let dst = (uv_y0 + sy) * w + x;
                uv_plane[dst..dst + sprite.width].copy_from_slice(src_uv);
            }
        }

        // 3. Checked binary marker strip at the top-left (always unoccluded).
        let id = marker_word(self.track, seq as u16);
        let (first_row, rest_rows) = y_plane.split_at_mut(w);
        for (index, &(x0, x1)) in self.marker_cells.iter().enumerate() {
            let luma = if id & (1 << (31 - index)) == 0 {
                MARKER_ZERO_Y
            } else {
                MARKER_ONE_Y
            };
            first_row[x0..x1].fill(luma);
        }
        let marker_row = &first_row[..self.marker_width];
        for row in rest_rows
            .chunks_exact_mut(w)
            .take(self.marker_height.saturating_sub(1))
        {
            row[..self.marker_width].copy_from_slice(marker_row);
        }
        for uv_row in uv_plane.chunks_exact_mut(w).take(self.uv_marker_height) {
            uv_row[..self.uv_marker_width].fill(CHROMA_NEUTRAL);
        }

        &self.frame
    }

    #[inline]
    fn scroll_offset(&self, seq: u32) -> (usize, usize) {
        let w = self.width;
        let h = self.height;
        let seq = seq as usize;
        let (scroll_x, scroll_y) = if self.track == 1 {
            (((seq % w) * 8) % w, ((seq % h) * 6) % h)
        } else {
            let raw_x = ((seq % w) * 10) % w;
            let scroll_x = if raw_x == 0 { 0 } else { w - raw_x };
            (scroll_x, ((seq % h) * 8) % h)
        };
        debug_assert!(scroll_x < w && scroll_x.is_multiple_of(2));
        debug_assert!(scroll_y < h && scroll_y.is_multiple_of(2));
        (scroll_x, scroll_y)
    }
}

#[inline]
fn marker_word(track: u8, seq: u16) -> u32 {
    let [hi, lo] = seq.to_be_bytes();
    let tag = 0xa0 | track;
    u32::from_be_bytes([tag, hi, lo, tag ^ hi ^ lo ^ 0x5a])
}

#[inline]
fn copy_wrapped_row(dest: &mut [u8], src: &[u8], offset: usize) {
    let split = dest.len() - offset;
    dest[..split].copy_from_slice(&src[offset..]);
    dest[split..].copy_from_slice(&src[..offset]);
}

#[inline]
fn bounce_even_coord(origin_step: usize, vel_step: i64, seq: u32, span_steps: usize) -> usize {
    if span_steps == 0 {
        return 0;
    }
    let period = (span_steps as i64) * 2;
    let phase = (origin_step as i64 + i64::from(seq) * vel_step).rem_euclid(period) as usize;
    let step = if phase > span_steps {
        2 * span_steps - phase
    } else {
        phase
    };
    step * 2
}

#[inline]
fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Convert 8-bit full-range RGB into 8-bit limited-range ITU-R BT.709 (Y, Cb, Cr).
/// Y is strictly in `16..=235`; Cb/Cr are strictly in `16..=240`.
#[inline]
fn rgb_to_bt709_limited(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    let r = i32::from(r);
    let g = i32::from(g);
    let b = i32::from(b);
    let y = 16 + ((11_966 * r + 40_254 * g + 4_064 * b + 32_768) >> 16);
    let u = 128 + ((-6_596 * r - 22_189 * g + 28_785 * b + 32_768) >> 16);
    let v = 128 + ((28_785 * r - 26_145 * g - 2_640 * b + 32_768) >> 16);
    (
        y.clamp(i32::from(LUMA_MIN), i32::from(LUMA_MAX)) as u8,
        u.clamp(i32::from(CHROMA_MIN), i32::from(CHROMA_MAX)) as u8,
        v.clamp(i32::from(CHROMA_MIN), i32::from(CHROMA_MAX)) as u8,
    )
}

#[inline]
fn apply_delta(value: u8, delta: i32, min: u8, max: u8) -> u8 {
    (i32::from(value) + delta).clamp(i32::from(min), i32::from(max)) as u8
}

#[inline]
fn sample_track1_rgb(x: usize, y: usize, width: usize, height: usize) -> (u8, u8, u8) {
    let tx = (x * 8) / width;
    let ty = (y * 6) / height;
    let (pr, pg, pb) = TRACK1_PALETTE[(tx + ty * 3) & 7];

    let u_grad = ((x * 255) / width) as i32;
    let v_grad = ((y * 255) / height) as i32;

    let mut r = (i32::from(pr) + u_grad) / 2;
    let mut g = (i32::from(pg) + (u_grad + v_grad) / 2) / 2;
    let mut b = (i32::from(pb) + (255 - v_grad)) / 2;

    if (x & 63) < 2 || (y & 63) < 2 {
        r += 44;
        g += 44;
        b += 44;
    }
    if (x + y) % 48 < 6 {
        r += 26;
        g -= 18;
        b += 34;
    }
    let dist = (x & 255).abs_diff(128) + (y & 255).abs_diff(128);
    if (dist & 15) < 2 {
        r -= 36;
        g += 28;
        b -= 20;
    }
    let fine = if ((tx ^ ty) & 1) == 0 {
        if ((x ^ y) & 1) == 0 { 16 } else { -16 }
    } else if ((x + y * 2) & 3) == 0 {
        20
    } else {
        -8
    };
    r += fine;
    g += fine;
    b += fine;

    (
        r.clamp(0, 255) as u8,
        g.clamp(0, 255) as u8,
        b.clamp(0, 255) as u8,
    )
}

#[inline]
fn sample_track2_rgb(x: usize, y: usize, width: usize, height: usize) -> (u8, u8, u8) {
    let v_grad = ((y * 255) / height) as i32;
    let (mut r, mut g, mut b) = if y * 5 < height * 3 {
        let bar = (x * TRACK2_BARS.len()) / width;
        let (br, bg, bb) = TRACK2_BARS[bar];
        let band_shift = (v_grad / 4) - 32;
        (
            i32::from(br) + band_shift,
            i32::from(bg) - band_shift / 2,
            i32::from(bb) + band_shift / 2,
        )
    } else {
        let col = (x * 12) / width;
        let row_band = (y * 10) / height;
        let (br, bg, bb) = TRACK2_BARS[(col * 3 + row_band) % TRACK2_BARS.len()];
        let inv_u = 255 - ((x * 255) / width) as i32;
        (
            (i32::from(br) + inv_u) / 2,
            (i32::from(bg) + v_grad) / 2,
            (i32::from(bb) + (255 - v_grad)) / 2,
        )
    };

    let anti_diag = (x + height - y) % 56;
    if anti_diag < 7 {
        r -= 32;
        g += 24;
        b += 38;
    }
    let xor_step = ((x ^ y) & 63) as i32 - 32;
    r += xor_step / 2;
    g -= xor_step / 3;
    b += xor_step / 2;

    let hatch = if ((x + y) & 3) == 0 || ((x + height - y) & 3) == 0 {
        18
    } else {
        -12
    };
    r += hatch;
    g += hatch;
    b += hatch;

    (
        r.clamp(0, 255) as u8,
        g.clamp(0, 255) as u8,
        b.clamp(0, 255) as u8,
    )
}

fn build_background(track: u8, width: usize, height: usize) -> (Vec<u8>, Vec<u8>) {
    let mut bg_y = vec![0u8; width * height];
    let mut bg_uv = vec![0u8; width * (height / 2)];
    let mut rng = if track == 1 {
        0x93ac_15d1_a7b8_c9d1u64
    } else {
        0x51e7_84a2_c0de_f00du64
    };
    let grain_scale = if track == 1 { 3 } else { 4 };

    for by in 0..(height / 2) {
        let y0 = by * 2;
        let y1 = y0 + 1;
        let y_row0 = y0 * width;
        let y_row1 = y1 * width;
        let uv_row = by * width;

        for bx in 0..(width / 2) {
            let x0 = bx * 2;
            let x1 = x0 + 1;

            let (p00, p10, p01, p11) = if track == 1 {
                (
                    sample_track1_rgb(x0, y0, width, height),
                    sample_track1_rgb(x1, y0, width, height),
                    sample_track1_rgb(x0, y1, width, height),
                    sample_track1_rgb(x1, y1, width, height),
                )
            } else {
                (
                    sample_track2_rgb(x0, y0, width, height),
                    sample_track2_rgb(x1, y0, width, height),
                    sample_track2_rgb(x0, y1, width, height),
                    sample_track2_rgb(x1, y1, width, height),
                )
            };

            let (ly00, u00, v00) = rgb_to_bt709_limited(p00.0, p00.1, p00.2);
            let (ly10, u10, v10) = rgb_to_bt709_limited(p10.0, p10.1, p10.2);
            let (ly01, u01, v01) = rgb_to_bt709_limited(p01.0, p01.1, p01.2);
            let (ly11, u11, v11) = rgb_to_bt709_limited(p11.0, p11.1, p11.2);

            let bits = splitmix64(&mut rng);
            let g00 = (((bits & 0x3f) as i32) - 32) * grain_scale / 4;
            let g10 = ((((bits >> 6) & 0x3f) as i32) - 32) * grain_scale / 4;
            let g01 = ((((bits >> 12) & 0x3f) as i32) - 32) * grain_scale / 4;
            let g11 = ((((bits >> 18) & 0x3f) as i32) - 32) * grain_scale / 4;
            let gu = ((((bits >> 24) & 0x0f) as i32) - 8) * 3 / 4;
            let gv = ((((bits >> 28) & 0x0f) as i32) - 8) * 3 / 4;

            bg_y[y_row0 + x0] = apply_delta(ly00, g00, LUMA_MIN, LUMA_MAX);
            bg_y[y_row0 + x1] = apply_delta(ly10, g10, LUMA_MIN, LUMA_MAX);
            bg_y[y_row1 + x0] = apply_delta(ly01, g01, LUMA_MIN, LUMA_MAX);
            bg_y[y_row1 + x1] = apply_delta(ly11, g11, LUMA_MIN, LUMA_MAX);

            let avg_u =
                ((u16::from(u00) + u16::from(u10) + u16::from(u01) + u16::from(u11) + 2) / 4) as u8;
            let avg_v =
                ((u16::from(v00) + u16::from(v10) + u16::from(v01) + u16::from(v11) + 2) / 4) as u8;

            bg_uv[uv_row + x0] = apply_delta(avg_u, gu, CHROMA_MIN, CHROMA_MAX);
            bg_uv[uv_row + x1] = apply_delta(avg_v, gv, CHROMA_MIN, CHROMA_MAX);
        }
    }

    (bg_y, bg_uv)
}

fn build_sprites(track: u8, width: usize, height: usize) -> Vec<Sprite> {
    let specs = if track == 1 {
        &TRACK1_SPRITES
    } else {
        &TRACK2_SPRITES
    };
    let max_w = (width / 4) & !1;
    let max_h = (height / 4) & !1;

    specs
        .iter()
        .map(|spec| {
            let sw = (((spec.base_w * width) / 3840) & !1).clamp(4, max_w);
            let sh = (((spec.base_h * height) / 2160) & !1).clamp(4, max_h);
            let mut y_plane = vec![0u8; sw * sh];
            let mut uv_plane = vec![0u8; sw * (sh / 2)];
            let mut rng = spec.seed ^ ((width as u64) << 16) ^ (height as u64);

            for by in 0..(sh / 2) {
                let y0 = by * 2;
                let y1 = y0 + 1;
                for bx in 0..(sw / 2) {
                    let x0 = bx * 2;
                    let x1 = x0 + 1;

                    let sample_px = |px: usize, py: usize| -> (u8, u8, u8) {
                        let is_border = px < 2 || px + 2 >= sw || py < 2 || py + 2 >= sh;
                        let is_cross = px == sw / 2 || py == sh / 2;
                        let (br, bg, bb) = if is_border || is_cross {
                            spec.accent_rgb
                        } else if ((px + py) & 7) < 2 {
                            (
                                ((u16::from(spec.rgb.0) + u16::from(spec.accent_rgb.0)) / 2) as u8,
                                ((u16::from(spec.rgb.1) + u16::from(spec.accent_rgb.1)) / 2) as u8,
                                ((u16::from(spec.rgb.2) + u16::from(spec.accent_rgb.2)) / 2) as u8,
                            )
                        } else {
                            spec.rgb
                        };
                        rgb_to_bt709_limited(br, bg, bb)
                    };

                    let (ly00, u00, v00) = sample_px(x0, y0);
                    let (ly10, u10, v10) = sample_px(x1, y0);
                    let (ly01, u01, v01) = sample_px(x0, y1);
                    let (ly11, u11, v11) = sample_px(x1, y1);

                    let bits = splitmix64(&mut rng);
                    let g00 = (((bits & 0x1f) as i32) - 16) / 2;
                    let g10 = ((((bits >> 5) & 0x1f) as i32) - 16) / 2;
                    let g01 = ((((bits >> 10) & 0x1f) as i32) - 16) / 2;
                    let g11 = ((((bits >> 15) & 0x1f) as i32) - 16) / 2;

                    y_plane[y0 * sw + x0] = apply_delta(ly00, g00, LUMA_MIN, LUMA_MAX);
                    y_plane[y0 * sw + x1] = apply_delta(ly10, g10, LUMA_MIN, LUMA_MAX);
                    y_plane[y1 * sw + x0] = apply_delta(ly01, g01, LUMA_MIN, LUMA_MAX);
                    y_plane[y1 * sw + x1] = apply_delta(ly11, g11, LUMA_MIN, LUMA_MAX);

                    let avg_u =
                        ((u16::from(u00) + u16::from(u10) + u16::from(u01) + u16::from(u11) + 2)
                            / 4) as u8;
                    let avg_v =
                        ((u16::from(v00) + u16::from(v10) + u16::from(v01) + u16::from(v11) + 2)
                            / 4) as u8;

                    uv_plane[by * sw + x0] = avg_u.clamp(CHROMA_MIN, CHROMA_MAX);
                    uv_plane[by * sw + x1] = avg_v.clamp(CHROMA_MIN, CHROMA_MAX);
                }
            }

            let span_steps_x = (width - sw) / 2;
            let span_steps_y = (height - sh) / 2;
            Sprite {
                width: sw,
                height: sh,
                y: y_plane,
                uv: uv_plane,
                origin_step_x: (spec.origin_num_x * span_steps_x) / 16,
                origin_step_y: (spec.origin_num_y * span_steps_y) / 16,
                vel_step_x: spec.vel_step_x,
                vel_step_y: spec.vel_step_y,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clocked;

    fn extract_marker_patch_nearest(frame: &[u8], width: usize, height: usize) -> Vec<u8> {
        let patch_w = MARKER_CELLS * clocked::CELL;
        let patch_h = clocked::CELL;
        let mut patch = vec![0u8; patch_w * patch_h];
        for py in 0..patch_h {
            let sy = (py * height) / clocked::HEIGHT;
            for px in 0..patch_w {
                let sx = (px * width) / clocked::WIDTH;
                patch[py * patch_w + px] = frame[sy * width + sx];
            }
        }
        patch
    }

    fn extract_marker_patch_box_4k(frame: &[u8]) -> Vec<u8> {
        let width = 3840usize;
        let scale = 6usize;
        let patch_w = MARKER_CELLS * clocked::CELL;
        let patch_h = clocked::CELL;
        let mut patch = vec![0u8; patch_w * patch_h];
        for py in 0..patch_h {
            for px in 0..patch_w {
                let mut sum = 0u32;
                for dy in 0..scale {
                    let row = (py * scale + dy) * width;
                    for dx in 0..scale {
                        sum += u32::from(frame[row + px * scale + dx]);
                    }
                }
                patch[py * patch_w + px] = ((sum + 18) / 36) as u8;
            }
        }
        patch
    }

    #[test]
    fn marker_constants_match_clocked_module() {
        assert_eq!(MARKER_BASE_WIDTH, clocked::WIDTH);
        assert_eq!(MARKER_BASE_HEIGHT, clocked::HEIGHT);
        assert_eq!(MARKER_BASE_CELL, clocked::CELL);
    }

    #[test]
    fn bt709_limited_conversion_matches_studio_primaries() {
        assert_eq!(rgb_to_bt709_limited(0, 0, 0), (16, 128, 128));
        assert_eq!(rgb_to_bt709_limited(255, 255, 255), (235, 128, 128));
        assert_eq!(rgb_to_bt709_limited(128, 128, 128), (126, 128, 128));
        assert_eq!(rgb_to_bt709_limited(255, 0, 0), (63, 102, 240));
        assert_eq!(rgb_to_bt709_limited(0, 255, 0), (173, 42, 26));
        assert_eq!(rgb_to_bt709_limited(0, 0, 255), (32, 240, 118));
    }

    #[test]
    fn rejects_invalid_track_and_dimensions() {
        assert!(NativeScene::new(0, 640, 360).is_err());
        assert!(NativeScene::new(3, 640, 360).is_err());
        assert!(NativeScene::new(1, 641, 360).is_err());
        assert!(NativeScene::new(1, 640, 361).is_err());
        assert!(NativeScene::new(1, 0, 0).is_err());
        assert!(NativeScene::new(1, 32, 36).is_err());
        assert!(NativeScene::new(1, 64, 20).is_err());
        assert!(NativeScene::new(1, 4098, 2160).is_err());
        assert!(NativeScene::new(1, 3840, 2162).is_err());
    }

    #[test]
    fn capture_reuses_two_surfaces_and_propagates_consumer_errors() {
        let mut pointers = std::collections::HashSet::new();
        let scene = NativeScene::new(1, 64, 36).unwrap();
        let result = scene
            .capture(Instant::now(), 120, 4, |seq, _, _, pixels| {
                pointers.insert(pixels.as_ptr() as usize);
                ensure!(seq < 4 && pixels.len() == 64 * 36 * 3 / 2);
                Ok(())
            })
            .unwrap();
        assert_eq!(
            (result.frames, result.frame_intervals, pointers.len()),
            (4, 3, 2)
        );
        let scene = NativeScene::new(2, 64, 36).unwrap();
        let error = scene
            .capture(Instant::now(), 120, 50, |_, _, _, _| {
                anyhow::bail!("encoder closed")
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "encoder closed");
        let panicked = std::panic::catch_unwind(|| {
            NativeScene::new(1, 64, 36)
                .unwrap()
                .capture(Instant::now(), 120, 50, |_, _, _, _| {
                    panic!("encoder panic")
                })
        });
        assert!(panicked.is_err());
    }

    #[test]
    fn marker_scales_and_roundtrips_with_decode_marker() {
        for (width, height) in [(640, 360), (1280, 720), (3840, 2160)] {
            for track in [1u8, 2u8] {
                let mut scene = NativeScene::new(track, width, height).expect("valid scene");
                let seqs: &[u32] = if width == 3840 {
                    &[0, 1, 256, 65_535, 65_536]
                } else {
                    &[0, 1, 17, 255, 256, 18_000, 65_535]
                };
                for &seq in seqs {
                    let frame = scene.render(seq);
                    assert_eq!(frame.len(), width * height * 3 / 2);

                    let mut patch = extract_marker_patch_nearest(frame, width, height);
                    assert_eq!(
                        clocked::decode_marker(&patch),
                        Some((track, u32::from(seq as u16)))
                    );

                    if width == 3840 && height == 2160 {
                        // Exact 96x96 cells across the top-left 3072x96 region.
                        let word = marker_word(track, seq as u16);
                        let uv_plane = &frame[width * height..];
                        for cell in 0..MARKER_CELLS {
                            let expected = if word & (1 << (31 - cell)) == 0 {
                                MARKER_ZERO_Y
                            } else {
                                MARKER_ONE_Y
                            };
                            let x0 = cell * 96;
                            let x1 = x0 + 95;
                            assert_eq!(frame[x0], expected);
                            assert_eq!(frame[x1], expected);
                            assert_eq!(frame[48 * width + x0 + 48], expected);
                            assert_eq!(frame[95 * width + x0], expected);
                            assert_eq!(frame[95 * width + x1], expected);
                            assert_eq!(uv_plane[x0], CHROMA_NEUTRAL);
                            assert_eq!(uv_plane[x0 + 1], CHROMA_NEUTRAL);
                            assert_eq!(uv_plane[47 * width + x0], CHROMA_NEUTRAL);
                            assert_eq!(uv_plane[47 * width + x0 + 1], CHROMA_NEUTRAL);
                        }
                        let box_patch = extract_marker_patch_box_4k(frame);
                        assert_eq!(
                            clocked::decode_marker(&box_patch),
                            Some((track, u32::from(seq as u16)))
                        );
                    }

                    // Corrupting the checksum cell must fail `decode_marker`.
                    for row in patch.chunks_exact_mut(MARKER_CELLS * clocked::CELL) {
                        for sample in &mut row[31 * clocked::CELL..] {
                            *sample = 255 - *sample;
                        }
                    }
                    assert_eq!(clocked::decode_marker(&patch), None);
                }
            }
        }
    }

    #[test]
    fn bt709_limited_range_and_dynamic_range_hold() {
        let (width, height) = (640, 360);
        let y_len = width * height;
        for track in [1u8, 2u8] {
            let mut scene = NativeScene::new(track, width, height).expect("valid scene");
            for seq in [0u32, 13, 120] {
                let frame = scene.render(seq);
                let y_plane = &frame[..y_len];
                let uv_plane = &frame[y_len..];

                let (mut y_min, mut y_max) = (u8::MAX, u8::MIN);
                for &y in y_plane {
                    assert!(
                        (LUMA_MIN..=LUMA_MAX).contains(&y),
                        "luma {y} outside limited BT.709 range"
                    );
                    y_min = y_min.min(y);
                    y_max = y_max.max(y);
                }
                assert!(
                    y_max - y_min > 120,
                    "insufficient luma contrast on track {track}"
                );

                let (mut u_min, mut u_max) = (u8::MAX, u8::MIN);
                let (mut v_min, mut v_max) = (u8::MAX, u8::MIN);
                for pair in uv_plane.chunks_exact(2) {
                    let (u, v) = (pair[0], pair[1]);
                    assert!(
                        (CHROMA_MIN..=CHROMA_MAX).contains(&u)
                            && (CHROMA_MIN..=CHROMA_MAX).contains(&v),
                        "chroma ({u}, {v}) outside limited BT.709 range"
                    );
                    u_min = u_min.min(u);
                    u_max = u_max.max(u);
                    v_min = v_min.min(v);
                    v_max = v_max.max(v);
                }
                assert!(u_max - u_min > 40, "insufficient U range on track {track}");
                assert!(v_max - v_min > 40, "insufficient V range on track {track}");
            }
        }
    }

    #[test]
    fn deterministic_distinct_tracks_and_full_resolution_motion() {
        let (width, height) = (640, 360);
        let y_len = width * height;
        let non_marker_y_start = 16 * width;

        let mut track1_a = NativeScene::new(1, width, height).expect("track 1a");
        let mut track1_b = NativeScene::new(1, width, height).expect("track 1b");
        let mut track2 = NativeScene::new(2, width, height).expect("track 2");

        let t1_seq0 = track1_a.render(0).to_vec();
        let t1_seq1 = track1_a.render(1).to_vec();
        let t1_seq17_sequential = track1_a.render(17).to_vec();
        let t1_seq17_direct = track1_b.render(17).to_vec();
        assert_eq!(t1_seq17_sequential, t1_seq17_direct);

        // Consecutive frames must move across the screen outside the marker strip.
        let moved_y = t1_seq0[non_marker_y_start..y_len]
            .iter()
            .zip(&t1_seq1[non_marker_y_start..y_len])
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            moved_y > (y_len - non_marker_y_start) * 8 / 10,
            "expected widespread frame-to-frame luma motion, got {moved_y}"
        );

        // Track 1 and track 2 must have distinct Y and UV content outside the marker.
        let t2_seq0 = track2.render(0).to_vec();
        let diff_y = t1_seq0[non_marker_y_start..y_len]
            .iter()
            .zip(&t2_seq0[non_marker_y_start..y_len])
            .filter(|(a, b)| a != b)
            .count();
        let diff_uv = t1_seq0[y_len..]
            .iter()
            .zip(&t2_seq0[y_len..])
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            diff_y > (y_len - non_marker_y_start) * 8 / 10,
            "expected distinct Y textures across tracks, got {diff_y}"
        );
        assert!(
            diff_uv > (t1_seq0.len() - y_len) * 7 / 10,
            "expected distinct UV textures across tracks, got {diff_uv}"
        );

        // Verify genuine per-pixel horizontal and vertical detail (not flat upscaled blocks).
        for frame in [&t1_seq0, &t2_seq0] {
            let mut h_diff_sum = 0u64;
            let mut v_diff_sum = 0u64;
            let mut count = 0u64;
            for y in 16..(height - 1) {
                let row = y * width;
                let next_row = (y + 1) * width;
                for x in 0..(width - 1) {
                    h_diff_sum += u64::from(frame[row + x].abs_diff(frame[row + x + 1]));
                    v_diff_sum += u64::from(frame[row + x].abs_diff(frame[next_row + x]));
                    count += 1;
                }
            }
            assert!(
                h_diff_sum / count >= 10 && v_diff_sum / count >= 10,
                "expected high-frequency per-pixel detail (h={}, v={})",
                h_diff_sum / count,
                v_diff_sum / count
            );
        }
    }
}
