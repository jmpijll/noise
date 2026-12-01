//! Fast, deterministic, CPU-generated full-resolution 10-bit P010
//! (limited-range BT.2020 NCL + SMPTE ST 2084 PQ) synthetic HDR scenes for
//! in-process hardware encoding.
//!
//! Each scene prebuilds a separately seeded wide-gamut background and moving
//! foreground sprites once during initialization, then composes each frame into
//! a preallocated P010 buffer via wrapped row copies before stamping:
//! - Six known neutral PQ reference patches (`x = 16+96*i..80+96*i, y = 24..56`
//!   in 640×360 reference coordinates, centered at `x = 48+96*i, y = 40`):
//!   ascending `[0.1, 1, 100, 203, 400, 1000]` cd/m² for scene 1 (odd tracks)
//!   and reversed for scene 2 (even tracks).
//! - The 32-cell checked binary frame marker (`x = 0..512, y = 0..16` in
//!   640×360 reference coordinates; bit 0 = 1 cd/m², bit 1 = 400 cd/m²),
//!   matching `clocked::decode_marker_word`.

use anyhow::{Result, ensure};

#[cfg(all(windows, feature = "native-nvidia"))]
#[path = "hdr_scene/gpu.rs"]
pub(crate) mod gpu;

const REF_WIDTH: usize = 640;
const REF_HEIGHT: usize = 360;
const MARKER_BASE_CELL: usize = 16;
const MARKER_CELLS: usize = 32;

const PATCH_COUNT: usize = 6;
const PATCH_REF_X0_BASE: usize = 16;
const PATCH_REF_X_STRIDE: usize = 96;
const PATCH_REF_WIDTH: usize = 64;
const PATCH_REF_Y0: usize = 24;
const PATCH_REF_Y1: usize = 56;

/// Minimum even width that keeps all 32 scaled marker cell centers strictly
/// inside their respective cells (`floor((8 + 16*i)*w/640) < floor((16*(i+1))*w/640)`).
pub(crate) const MIN_WIDTH: usize = 80;
pub(crate) const MIN_HEIGHT: usize = 36;
pub(crate) const MAX_WIDTH: usize = 4096;
pub(crate) const MAX_HEIGHT: usize = 2160;

// ITU-R BT.2100 Table 9 narrow-range 10-bit bounds.
const LUMA_MIN_10: u16 = 64;
const LUMA_MAX_10: u16 = 940;
const CHROMA_MIN_10: u16 = 64;
const CHROMA_MAX_10: u16 = 960;
const CHROMA_NEUTRAL_10: u16 = 512;

// SMPTE ST 2084 / ITU-R BT.2100 PQ constants.
const PQ_M1: f64 = 2610.0 / 16384.0;
const PQ_M2: f64 = 2523.0 / 32.0;
const PQ_C1: f64 = 3424.0 / 4096.0;
const PQ_C2: f64 = 2413.0 / 128.0;
const PQ_C3: f64 = 2392.0 / 128.0;
const PQ_PEAK_NITS: f64 = 10_000.0;

const MARKER_ZERO_NITS: f64 = 1.0;
const MARKER_ONE_NITS: f64 = 400.0;

/// Known neutral reference patch luminances (cd/m²) for odd tracks (scene 1);
/// even tracks (scene 2) stamp the reversed order.
pub(crate) const PATCH_NITS_ASCENDING: [f64; PATCH_COUNT] = [0.1, 1.0, 100.0, 203.0, 400.0, 1000.0];

// Linear BT.2020 RGB palette colors in cd/m² (nits) for scene 1 (odd tracks).
const SCENE1_PALETTE_NITS: [(f64, f64, f64); 8] = [
    (12.0, 48.0, 220.0),  // deep HDR cobalt
    (15.0, 240.0, 210.0), // bright HDR teal
    (680.0, 310.0, 18.0), // glowing HDR amber
    (520.0, 24.0, 68.0),  // vivid HDR crimson
    (24.0, 360.0, 90.0),  // lush HDR emerald
    (280.0, 55.0, 540.0), // electric HDR violet
    (60.0, 95.0, 130.0),  // cool HDR slate
    (820.0, 640.0, 40.0), // bright HDR gold
];

// Linear BT.2020 RGB bar colors in cd/m² (nits) for scene 2 (even tracks).
const SCENE2_BARS_NITS: [(f64, f64, f64); 7] = [
    (450.0, 450.0, 450.0), // bright neutral HDR white
    (780.0, 720.0, 16.0),  // wide-gamut HDR yellow
    (16.0, 580.0, 620.0),  // wide-gamut HDR cyan
    (20.0, 520.0, 40.0),   // wide-gamut HDR green
    (640.0, 24.0, 580.0),  // wide-gamut HDR magenta
    (720.0, 20.0, 24.0),   // wide-gamut HDR red
    (24.0, 50.0, 680.0),   // wide-gamut HDR blue
];

#[derive(Clone, Copy)]
struct HdrSpriteSpec {
    base_w: usize,
    base_h: usize,
    origin_num_x: usize,
    origin_num_y: usize,
    vel_step_x: i64,
    vel_step_y: i64,
    rgb_nits: (f64, f64, f64),
    accent_nits: (f64, f64, f64),
    seed: u64,
}

const SCENE1_SPRITES: [HdrSpriteSpec; 4] = [
    HdrSpriteSpec {
        base_w: 256,
        base_h: 144,
        origin_num_x: 2,
        origin_num_y: 5,
        vel_step_x: 3,
        vel_step_y: -2,
        rgb_nits: (760.0, 120.0, 28.0),
        accent_nits: (920.0, 880.0, 700.0),
        seed: 0x31a2_b3c4_d5e6_7701,
    },
    HdrSpriteSpec {
        base_w: 192,
        base_h: 192,
        origin_num_x: 11,
        origin_num_y: 4,
        vel_step_x: -5,
        vel_step_y: 3,
        rgb_nits: (18.0, 540.0, 460.0),
        accent_nits: (8.0, 14.0, 26.0),
        seed: 0x42b3_c4d5_e6f7_8802,
    },
    HdrSpriteSpec {
        base_w: 320,
        base_h: 96,
        origin_num_x: 5,
        origin_num_y: 12,
        vel_step_x: 7,
        vel_step_y: 2,
        rgb_nits: (840.0, 620.0, 24.0),
        accent_nits: (36.0, 14.0, 120.0),
        seed: 0x53c4_d5e6_f708_9903,
    },
    HdrSpriteSpec {
        base_w: 160,
        base_h: 128,
        origin_num_x: 13,
        origin_num_y: 10,
        vel_step_x: -2,
        vel_step_y: -5,
        rgb_nits: (420.0, 48.0, 760.0),
        accent_nits: (860.0, 900.0, 940.0),
        seed: 0x64d5_e6f7_0819_aa04,
    },
];

const SCENE2_SPRITES: [HdrSpriteSpec; 4] = [
    HdrSpriteSpec {
        base_w: 224,
        base_h: 160,
        origin_num_x: 12,
        origin_num_y: 6,
        vel_step_x: -4,
        vel_step_y: 3,
        rgb_nits: (24.0, 380.0, 820.0),
        accent_nits: (900.0, 780.0, 120.0),
        seed: 0x9182_7364_5546_e711,
    },
    HdrSpriteSpec {
        base_w: 288,
        base_h: 112,
        origin_num_x: 3,
        origin_num_y: 11,
        vel_step_x: 6,
        vel_step_y: -2,
        rgb_nits: (700.0, 36.0, 320.0),
        accent_nits: (10.0, 20.0, 24.0),
        seed: 0xa293_8475_6657_f812,
    },
    HdrSpriteSpec {
        base_w: 176,
        base_h: 176,
        origin_num_x: 9,
        origin_num_y: 8,
        vel_step_x: -3,
        vel_step_y: -7,
        rgb_nits: (44.0, 680.0, 92.0),
        accent_nits: (880.0, 880.0, 920.0),
        seed: 0xb3a4_9586_7768_0913,
    },
    HdrSpriteSpec {
        base_w: 208,
        base_h: 128,
        origin_num_x: 6,
        origin_num_y: 3,
        vel_step_x: 5,
        vel_step_y: 4,
        rgb_nits: (860.0, 260.0, 20.0),
        accent_nits: (16.0, 22.0, 96.0),
        seed: 0xc4b5_a697_8879_1a14,
    },
];

struct HdrSprite {
    width: usize,
    height: usize,
    /// Pre-shifted P010 LE luma rows (`width * height * 2` bytes).
    y: Vec<u8>,
    /// Pre-shifted P010 LE interleaved UV rows (`width * (height / 2) * 2` bytes).
    uv: Vec<u8>,
    origin_step_x: usize,
    origin_step_y: usize,
    vel_step_x: i64,
    vel_step_y: i64,
}

struct PatchStamp {
    x0_bytes: usize,
    x1_bytes: usize,
    y0: usize,
    y1: usize,
    /// One pre-filled P010 LE luma row of length `x1_bytes - x0_bytes`.
    y_row: Vec<u8>,
    uv_x0_bytes: usize,
    uv_x1_bytes: usize,
    uv_y0: usize,
    uv_y1: usize,
}

/// SMPTE ST 2084 inverse EOTF: linear luminance in cd/m² (nits) to normalized
/// non-linear PQ signal `E'` in `[0, 1]`.
pub(crate) fn pq_oetf(nits: f64) -> f64 {
    let y = (nits / PQ_PEAK_NITS).clamp(0.0, 1.0);
    if y == 0.0 {
        return 0.0;
    }
    let ym1 = y.powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * ym1) / (1.0 + PQ_C3 * ym1)).powf(PQ_M2)
}

/// Quantize a neutral linear luminance in cd/m² (nits) to a 10-bit limited-range
/// PQ luma code in `64..=940` (ITU-R BT.2100 Table 9).
pub(crate) fn pq_nits_to_limited_y10(nits: f64) -> u16 {
    (876.0 * pq_oetf(nits) + 64.0)
        .round()
        .clamp(f64::from(LUMA_MIN_10), f64::from(LUMA_MAX_10)) as u16
}

/// Pack a 10-bit code into the top 10 bits of a P010 `u16` sample (6 LSBs zero).
#[inline]
pub(crate) const fn p010_sample(code10: u16) -> u16 {
    (code10 & 0x03ff) << 6
}

/// Validate coded frame dimensions for [`HdrScene`].
pub(crate) fn validate_dimensions(width: usize, height: usize) -> Result<()> {
    ensure!(
        (MIN_WIDTH..=MAX_WIDTH).contains(&width) && width.is_multiple_of(2),
        "HDR scene width must be an even value in {MIN_WIDTH}..={MAX_WIDTH}, got {width}"
    );
    ensure!(
        (MIN_HEIGHT..=MAX_HEIGHT).contains(&height) && height.is_multiple_of(2),
        "HDR scene height must be an even value in {MIN_HEIGHT}..={MAX_HEIGHT}, got {height}"
    );
    Ok(())
}

/// Preallocated, deterministic full-resolution P010 (limited-range BT.2020 NCL
/// with PQ) scene generator with two distinct scene seeds, colored HDR motion,
/// six neutral known-luminance reference patches, and the 32-cell checked
/// binary marker strip.
pub(crate) struct HdrScene {
    scene: u8,
    width: usize,
    height: usize,
    /// Cached full-frame background Y plane in P010 LE (`width * height * 2` bytes).
    bg_y: Vec<u8>,
    /// Cached full-frame background UV plane in P010 LE (`width * (height / 2) * 2` bytes).
    bg_uv: Vec<u8>,
    sprites: Vec<HdrSprite>,
    patches: [PatchStamp; PATCH_COUNT],
    /// Preallocated packed P010 LE output frame (`width * height * 3` bytes).
    frame: Vec<u8>,
    /// Byte ranges `[x0_bytes, x1_bytes)` within row 0 for the 32 marker cells.
    marker_cells: [(usize, usize); MARKER_CELLS],
    marker_zero_cell: Vec<u8>,
    marker_one_cell: Vec<u8>,
    marker_width_bytes: usize,
    marker_height: usize,
    uv_marker_width_bytes: usize,
    uv_marker_height: usize,
    /// Full-width neutral UV row (`CHROMA_NEUTRAL_10 << 6`) for fast `memcpy` stamps.
    neutral_uv_row: Vec<u8>,
}

impl HdrScene {
    pub(super) fn exchange_surface(&mut self, spare: Vec<u8>) -> Vec<u8> {
        std::mem::replace(&mut self.frame, spare)
    }

    /// Allocate and prebuild the full-resolution P010 background, sprites, and
    /// static marker/patch templates for `scene` (`1` for odd tracks, `2` for
    /// even tracks) at even dimensions `width × height`.
    pub(crate) fn new(scene: u8, width: usize, height: usize) -> Result<Self> {
        ensure!(
            matches!(scene, 1 | 2),
            "HDR scene ID must be 1 or 2, got {scene}"
        );
        validate_dimensions(width, height)?;

        let (bg_y, bg_uv) = build_background(scene, width, height);
        let sprites = build_sprites(scene, width, height);
        let patches = build_patches(scene, width, height);
        let frame = vec![0u8; width * height * 3];

        let mut marker_cells = [(0usize, 0usize); MARKER_CELLS];
        let mut max_cell_px = 0usize;
        for (index, bounds) in marker_cells.iter_mut().enumerate() {
            let x0 = (index * MARKER_BASE_CELL * width) / REF_WIDTH;
            let x1 = ((index + 1) * MARKER_BASE_CELL * width) / REF_WIDTH;
            max_cell_px = max_cell_px.max(x1 - x0);
            *bounds = (x0 * 2, x1 * 2);
        }
        let marker_zero_cell =
            fill_p010_bytes(max_cell_px, pq_nits_to_limited_y10(MARKER_ZERO_NITS));
        let marker_one_cell = fill_p010_bytes(max_cell_px, pq_nits_to_limited_y10(MARKER_ONE_NITS));
        let marker_width_bytes = marker_cells[MARKER_CELLS - 1].1;
        let marker_width_px = marker_width_bytes / 2;
        let marker_height = (MARKER_BASE_CELL * height).div_ceil(REF_HEIGHT).min(height);
        let uv_marker_width_bytes = marker_width_px.next_multiple_of(2).min(width) * 2;
        let uv_marker_height = marker_height.div_ceil(2).min(height / 2);
        let neutral_uv_row = fill_p010_bytes(width, CHROMA_NEUTRAL_10);

        Ok(Self {
            scene,
            width,
            height,
            bg_y,
            bg_uv,
            sprites,
            patches,
            frame,
            marker_cells,
            marker_zero_cell,
            marker_one_cell,
            marker_width_bytes,
            marker_height,
            uv_marker_width_bytes,
            uv_marker_height,
            neutral_uv_row,
        })
    }

    /// Deterministically compose P010 frame `seq` into the internal buffer and
    /// return the packed Y + interleaved UV slice (`width * height * 3` bytes).
    ///
    /// Performs zero heap allocations. The six neutral reference patches and
    /// the top-left 32-cell marker strip are stamped last so they are never
    /// occluded by moving objects.
    pub(crate) fn render(&mut self, seq: u32) -> &[u8] {
        let w = self.width;
        let h = self.height;
        let uv_h = h / 2;
        let row_bytes = w * 2;
        let y_len = row_bytes * h;

        let (scroll_x, scroll_y) = self.scroll_offset(seq);
        let scroll_x_bytes = scroll_x * 2;
        let (y_plane, uv_plane) = self.frame.split_at_mut(y_len);

        // 1. Wrapped background copy for Y and 4:2:0 UV (even `scroll_x` keeps
        //    `scroll_x_bytes` aligned to 4-byte `(U16, V16)` chroma pairs).
        let mut src_row = scroll_y;
        for dest in y_plane.chunks_exact_mut(row_bytes) {
            let src = &self.bg_y[src_row * row_bytes..(src_row + 1) * row_bytes];
            copy_wrapped_row(dest, src, scroll_x_bytes);
            src_row += 1;
            if src_row == h {
                src_row = 0;
            }
        }

        let mut src_uv_row = scroll_y / 2;
        for dest in uv_plane.chunks_exact_mut(row_bytes) {
            let src = &self.bg_uv[src_uv_row * row_bytes..(src_uv_row + 1) * row_bytes];
            copy_wrapped_row(dest, src, scroll_x_bytes);
            src_uv_row += 1;
            if src_uv_row == uv_h {
                src_uv_row = 0;
            }
        }

        // 2. Independently moving textured HDR foreground sprites.
        for sprite in &self.sprites {
            let span_steps_x = (w - sprite.width) / 2;
            let span_steps_y = (h - sprite.height) / 2;
            let x = bounce_even_coord(sprite.origin_step_x, sprite.vel_step_x, seq, span_steps_x);
            let y = bounce_even_coord(sprite.origin_step_y, sprite.vel_step_y, seq, span_steps_y);
            let x_bytes = x * 2;
            let sprite_row_bytes = sprite.width * 2;

            for (sy, src_y) in sprite.y.chunks_exact(sprite_row_bytes).enumerate() {
                let dst = (y + sy) * row_bytes + x_bytes;
                y_plane[dst..dst + sprite_row_bytes].copy_from_slice(src_y);
            }
            let uv_y0 = y / 2;
            for (sy, src_uv) in sprite.uv.chunks_exact(sprite_row_bytes).enumerate() {
                let dst = (uv_y0 + sy) * row_bytes + x_bytes;
                uv_plane[dst..dst + sprite_row_bytes].copy_from_slice(src_uv);
            }
        }

        // 3. Six neutral known-luminance PQ reference patches (always unoccluded).
        for patch in &self.patches {
            for row in patch.y0..patch.y1 {
                let base = row * row_bytes;
                y_plane[base + patch.x0_bytes..base + patch.x1_bytes].copy_from_slice(&patch.y_row);
            }
            let neutral_uv = &self.neutral_uv_row[..patch.uv_x1_bytes - patch.uv_x0_bytes];
            for uv_row in patch.uv_y0..patch.uv_y1 {
                let base = uv_row * row_bytes;
                uv_plane[base + patch.uv_x0_bytes..base + patch.uv_x1_bytes]
                    .copy_from_slice(neutral_uv);
            }
        }

        // 4. Checked binary PQ marker strip at the top-left (always unoccluded).
        let id = marker_word(self.scene, seq as u16);
        let (first_row, rest_rows) = y_plane.split_at_mut(row_bytes);
        for (index, &(x0_b, x1_b)) in self.marker_cells.iter().enumerate() {
            let src = if id & (1 << (31 - index)) == 0 {
                &self.marker_zero_cell[..x1_b - x0_b]
            } else {
                &self.marker_one_cell[..x1_b - x0_b]
            };
            first_row[x0_b..x1_b].copy_from_slice(src);
        }
        let marker_row = &first_row[..self.marker_width_bytes];
        for row in rest_rows
            .chunks_exact_mut(row_bytes)
            .take(self.marker_height.saturating_sub(1))
        {
            row[..self.marker_width_bytes].copy_from_slice(marker_row);
        }
        let neutral_marker_uv = &self.neutral_uv_row[..self.uv_marker_width_bytes];
        for uv_row in uv_plane
            .chunks_exact_mut(row_bytes)
            .take(self.uv_marker_height)
        {
            uv_row[..self.uv_marker_width_bytes].copy_from_slice(neutral_marker_uv);
        }

        &self.frame
    }

    #[inline]
    fn scroll_offset(&self, seq: u32) -> (usize, usize) {
        let w = self.width;
        let h = self.height;
        let seq = seq as usize;
        let (scroll_x, scroll_y) = if self.scene == 1 {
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
fn marker_word(scene: u8, seq: u16) -> u32 {
    let [hi, lo] = seq.to_be_bytes();
    let tag = 0xa0 | scene;
    u32::from_be_bytes([tag, hi, lo, tag ^ hi ^ lo ^ 0x5a])
}

#[inline]
fn copy_wrapped_row(dest: &mut [u8], src: &[u8], offset_bytes: usize) {
    let split = dest.len() - offset_bytes;
    dest[..split].copy_from_slice(&src[offset_bytes..]);
    dest[split..].copy_from_slice(&src[..offset_bytes]);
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

#[inline]
fn fill_p010_bytes(samples: usize, code10: u16) -> Vec<u8> {
    let bytes = p010_sample(code10).to_le_bytes();
    let mut out = vec![0u8; samples * 2];
    for chunk in out.chunks_exact_mut(2) {
        chunk.copy_from_slice(&bytes);
    }
    out
}

#[inline]
fn write_p010(buf: &mut [u8], sample_index: usize, code10: u16) {
    let bytes = p010_sample(code10).to_le_bytes();
    let off = sample_index * 2;
    buf[off] = bytes[0];
    buf[off + 1] = bytes[1];
}

#[inline]
fn nits_rgb_to_pq10((r, g, b): (f64, f64, f64)) -> (u16, u16, u16) {
    let conv = |nits: f64| (pq_oetf(nits) * 1023.0).round().clamp(0.0, 1023.0) as u16;
    (conv(r), conv(g), conv(b))
}

/// Convert 10-bit PQ-encoded BT.2020 R'G'B' (`0..=1023`) to 10-bit limited-range
/// ITU-R BT.2020 NCL `(Y, Cb, Cr)` (`Y` in `64..=940`, `Cb/Cr` in `64..=960`).
///
/// Uses `KR = 0.2627, KG = 0.6780, KB = 0.0593` scaled to 16-bit fixed point
/// with exact zero-sum chroma rows so neutral `R' == G' == B'` maps to `512`.
#[inline]
fn pq_rgb10_to_bt2020_limited(r: u16, g: u16, b: u16) -> (u16, u16, u16) {
    let r = i32::from(r);
    let g = i32::from(g);
    let b = i32::from(b);
    let y = 64 + ((14_743 * r + 38_050 * g + 3_328 * b + 32_768) >> 16);
    let u = 512 + ((-8_012 * r - 20_677 * g + 28_689 * b + 32_768) >> 16);
    let v = 512 + ((28_689 * r - 26_381 * g - 2_308 * b + 32_768) >> 16);
    (
        y.clamp(i32::from(LUMA_MIN_10), i32::from(LUMA_MAX_10)) as u16,
        u.clamp(i32::from(CHROMA_MIN_10), i32::from(CHROMA_MAX_10)) as u16,
        v.clamp(i32::from(CHROMA_MIN_10), i32::from(CHROMA_MAX_10)) as u16,
    )
}

#[inline]
fn apply_delta_10(value: u16, delta: i32, min: u16, max: u16) -> u16 {
    (i32::from(value) + delta).clamp(i32::from(min), i32::from(max)) as u16
}

#[inline]
fn sample_scene1_pq10(
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    palette: &[(u16, u16, u16); 8],
) -> (u16, u16, u16) {
    let tx = (x * 8) / width;
    let ty = (y * 6) / height;
    let (pr, pg, pb) = palette[(tx + ty * 3) & 7];

    // Smooth PQ ramps spanning ~0.5 cd/m² (code ~110) to ~1500 cd/m² (code ~795).
    let u_grad = 120 + ((x * 680) / width) as i32;
    let v_grad = 120 + ((y * 680) / height) as i32;

    let mut r = (i32::from(pr) * 2 + u_grad) / 3;
    let mut g = (i32::from(pg) * 2 + (u_grad + v_grad) / 2) / 3;
    let mut b = (i32::from(pb) * 2 + (920 - v_grad)) / 3;

    if (x & 63) < 2 || (y & 63) < 2 {
        r += 140;
        g += 140;
        b += 140;
    }
    if (x + y) % 48 < 6 {
        r += 84;
        g -= 56;
        b += 108;
    }
    let dist = (x & 255).abs_diff(128) + (y & 255).abs_diff(128);
    if (dist & 15) < 2 {
        r -= 112;
        g += 92;
        b -= 68;
    }
    let fine = if ((tx ^ ty) & 1) == 0 {
        if ((x ^ y) & 1) == 0 { 48 } else { -48 }
    } else if ((x + y * 2) & 3) == 0 {
        60
    } else {
        -24
    };
    r += fine;
    g += fine;
    b += fine;

    (
        r.clamp(0, 1023) as u16,
        g.clamp(0, 1023) as u16,
        b.clamp(0, 1023) as u16,
    )
}

#[inline]
fn sample_scene2_pq10(
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    bars: &[(u16, u16, u16); 7],
) -> (u16, u16, u16) {
    let v_grad = 120 + ((y * 680) / height) as i32;
    let (mut r, mut g, mut b) = if y * 5 < height * 3 {
        let bar = (x * bars.len()) / width;
        let (br, bg, bb) = bars[bar];
        let band_shift = (v_grad - 460) / 3;
        (
            i32::from(br) + band_shift,
            i32::from(bg) - band_shift / 2,
            i32::from(bb) + band_shift / 2,
        )
    } else {
        let col = (x * 12) / width;
        let row_band = (y * 10) / height;
        let (br, bg, bb) = bars[(col * 3 + row_band) % bars.len()];
        let inv_u = 800 - ((x * 680) / width) as i32;
        (
            (i32::from(br) * 2 + inv_u) / 3,
            (i32::from(bg) * 2 + v_grad) / 3,
            (i32::from(bb) * 2 + (920 - v_grad)) / 3,
        )
    };

    let anti_diag = (x + height - y) % 56;
    if anti_diag < 7 {
        r -= 96;
        g += 76;
        b += 116;
    }
    let xor_step = (((x ^ y) & 63) as i32 - 32) * 3;
    r += xor_step / 2;
    g -= xor_step / 3;
    b += xor_step / 2;

    let hatch = if ((x + y) & 3) == 0 || ((x + height - y) & 3) == 0 {
        52
    } else {
        -36
    };
    r += hatch;
    g += hatch;
    b += hatch;

    (
        r.clamp(0, 1023) as u16,
        g.clamp(0, 1023) as u16,
        b.clamp(0, 1023) as u16,
    )
}

fn build_background(scene: u8, width: usize, height: usize) -> (Vec<u8>, Vec<u8>) {
    let mut bg_y = vec![0u8; width * height * 2];
    let mut bg_uv = vec![0u8; width * (height / 2) * 2];
    let palette1 = SCENE1_PALETTE_NITS.map(nits_rgb_to_pq10);
    let bars2 = SCENE2_BARS_NITS.map(nits_rgb_to_pq10);

    let mut rng = if scene == 1 {
        0x72bd_26e2_b8c9_dae1u64
    } else {
        0x61f8_95b3_d1ef_011eu64
    };
    let grain_scale = if scene == 1 { 3 } else { 4 };

    for by in 0..(height / 2) {
        let y0 = by * 2;
        let y1 = y0 + 1;
        let y_row0 = y0 * width;
        let y_row1 = y1 * width;
        let uv_row = by * width;

        for bx in 0..(width / 2) {
            let x0 = bx * 2;
            let x1 = x0 + 1;

            let (p00, p10, p01, p11) = if scene == 1 {
                (
                    sample_scene1_pq10(x0, y0, width, height, &palette1),
                    sample_scene1_pq10(x1, y0, width, height, &palette1),
                    sample_scene1_pq10(x0, y1, width, height, &palette1),
                    sample_scene1_pq10(x1, y1, width, height, &palette1),
                )
            } else {
                (
                    sample_scene2_pq10(x0, y0, width, height, &bars2),
                    sample_scene2_pq10(x1, y0, width, height, &bars2),
                    sample_scene2_pq10(x0, y1, width, height, &bars2),
                    sample_scene2_pq10(x1, y1, width, height, &bars2),
                )
            };

            let (ly00, u00, v00) = pq_rgb10_to_bt2020_limited(p00.0, p00.1, p00.2);
            let (ly10, u10, v10) = pq_rgb10_to_bt2020_limited(p10.0, p10.1, p10.2);
            let (ly01, u01, v01) = pq_rgb10_to_bt2020_limited(p01.0, p01.1, p01.2);
            let (ly11, u11, v11) = pq_rgb10_to_bt2020_limited(p11.0, p11.1, p11.2);

            let bits = splitmix64(&mut rng);
            let g00 = (((bits & 0x3f) as i32) - 32) * grain_scale;
            let g10 = ((((bits >> 6) & 0x3f) as i32) - 32) * grain_scale;
            let g01 = ((((bits >> 12) & 0x3f) as i32) - 32) * grain_scale;
            let g11 = ((((bits >> 18) & 0x3f) as i32) - 32) * grain_scale;
            let gu = ((((bits >> 24) & 0x0f) as i32) - 8) * 3;
            let gv = ((((bits >> 28) & 0x0f) as i32) - 8) * 3;

            write_p010(
                &mut bg_y,
                y_row0 + x0,
                apply_delta_10(ly00, g00, LUMA_MIN_10, LUMA_MAX_10),
            );
            write_p010(
                &mut bg_y,
                y_row0 + x1,
                apply_delta_10(ly10, g10, LUMA_MIN_10, LUMA_MAX_10),
            );
            write_p010(
                &mut bg_y,
                y_row1 + x0,
                apply_delta_10(ly01, g01, LUMA_MIN_10, LUMA_MAX_10),
            );
            write_p010(
                &mut bg_y,
                y_row1 + x1,
                apply_delta_10(ly11, g11, LUMA_MIN_10, LUMA_MAX_10),
            );

            let avg_u = ((u32::from(u00) + u32::from(u10) + u32::from(u01) + u32::from(u11) + 2)
                / 4) as u16;
            let avg_v = ((u32::from(v00) + u32::from(v10) + u32::from(v01) + u32::from(v11) + 2)
                / 4) as u16;

            write_p010(
                &mut bg_uv,
                uv_row + x0,
                apply_delta_10(avg_u, gu, CHROMA_MIN_10, CHROMA_MAX_10),
            );
            write_p010(
                &mut bg_uv,
                uv_row + x1,
                apply_delta_10(avg_v, gv, CHROMA_MIN_10, CHROMA_MAX_10),
            );
        }
    }

    (bg_y, bg_uv)
}

fn build_sprites(scene: u8, width: usize, height: usize) -> Vec<HdrSprite> {
    let specs = if scene == 1 {
        &SCENE1_SPRITES
    } else {
        &SCENE2_SPRITES
    };
    let max_w = (width / 4) & !1;
    let max_h = (height / 4) & !1;

    specs
        .iter()
        .map(|spec| {
            let sw = (((spec.base_w * width) / 3840) & !1).clamp(4, max_w);
            let sh = (((spec.base_h * height) / 2160) & !1).clamp(4, max_h);
            let mut y_plane = vec![0u8; sw * sh * 2];
            let mut uv_plane = vec![0u8; sw * (sh / 2) * 2];
            let mut rng = spec.seed ^ ((width as u64) << 16) ^ (height as u64);

            let base_pq = nits_rgb_to_pq10(spec.rgb_nits);
            let accent_pq = nits_rgb_to_pq10(spec.accent_nits);
            let mid_pq = (
                (base_pq.0 + accent_pq.0) / 2,
                (base_pq.1 + accent_pq.1) / 2,
                (base_pq.2 + accent_pq.2) / 2,
            );

            for by in 0..(sh / 2) {
                let y0 = by * 2;
                let y1 = y0 + 1;
                for bx in 0..(sw / 2) {
                    let x0 = bx * 2;
                    let x1 = x0 + 1;

                    let sample_px = |px: usize, py: usize| -> (u16, u16, u16) {
                        let is_border = px < 2 || px + 2 >= sw || py < 2 || py + 2 >= sh;
                        let is_cross = px == sw / 2 || py == sh / 2;
                        let (r, g, b) = if is_border || is_cross {
                            accent_pq
                        } else if ((px + py) & 7) < 2 {
                            mid_pq
                        } else {
                            base_pq
                        };
                        pq_rgb10_to_bt2020_limited(r, g, b)
                    };

                    let (ly00, u00, v00) = sample_px(x0, y0);
                    let (ly10, u10, v10) = sample_px(x1, y0);
                    let (ly01, u01, v01) = sample_px(x0, y1);
                    let (ly11, u11, v11) = sample_px(x1, y1);

                    let bits = splitmix64(&mut rng);
                    let g00 = (((bits & 0x1f) as i32) - 16) * 2;
                    let g10 = ((((bits >> 5) & 0x1f) as i32) - 16) * 2;
                    let g01 = ((((bits >> 10) & 0x1f) as i32) - 16) * 2;
                    let g11 = ((((bits >> 15) & 0x1f) as i32) - 16) * 2;

                    write_p010(
                        &mut y_plane,
                        y0 * sw + x0,
                        apply_delta_10(ly00, g00, LUMA_MIN_10, LUMA_MAX_10),
                    );
                    write_p010(
                        &mut y_plane,
                        y0 * sw + x1,
                        apply_delta_10(ly10, g10, LUMA_MIN_10, LUMA_MAX_10),
                    );
                    write_p010(
                        &mut y_plane,
                        y1 * sw + x0,
                        apply_delta_10(ly01, g01, LUMA_MIN_10, LUMA_MAX_10),
                    );
                    write_p010(
                        &mut y_plane,
                        y1 * sw + x1,
                        apply_delta_10(ly11, g11, LUMA_MIN_10, LUMA_MAX_10),
                    );

                    let avg_u =
                        ((u32::from(u00) + u32::from(u10) + u32::from(u01) + u32::from(u11) + 2)
                            / 4) as u16;
                    let avg_v =
                        ((u32::from(v00) + u32::from(v10) + u32::from(v01) + u32::from(v11) + 2)
                            / 4) as u16;

                    write_p010(
                        &mut uv_plane,
                        by * sw + x0,
                        avg_u.clamp(CHROMA_MIN_10, CHROMA_MAX_10),
                    );
                    write_p010(
                        &mut uv_plane,
                        by * sw + x1,
                        avg_v.clamp(CHROMA_MIN_10, CHROMA_MAX_10),
                    );
                }
            }

            let span_steps_x = (width - sw) / 2;
            let span_steps_y = (height - sh) / 2;
            HdrSprite {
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

fn build_patches(scene: u8, width: usize, height: usize) -> [PatchStamp; PATCH_COUNT] {
    let y0 = (PATCH_REF_Y0 * height) / REF_HEIGHT;
    let y1 = (PATCH_REF_Y1 * height) / REF_HEIGHT;
    let uv_y0 = y0 / 2;
    let uv_y1 = y1.div_ceil(2).min(height / 2);

    std::array::from_fn(|i| {
        let nits = if scene == 1 {
            PATCH_NITS_ASCENDING[i]
        } else {
            PATCH_NITS_ASCENDING[PATCH_COUNT - 1 - i]
        };
        let y10 = pq_nits_to_limited_y10(nits);
        let ref_x0 = PATCH_REF_X0_BASE + PATCH_REF_X_STRIDE * i;
        let ref_x1 = ref_x0 + PATCH_REF_WIDTH;
        let x0 = (ref_x0 * width) / REF_WIDTH;
        let x1 = (ref_x1 * width) / REF_WIDTH;
        let uv_x0 = x0 & !1;
        let uv_x1 = x1.next_multiple_of(2).min(width);
        PatchStamp {
            x0_bytes: x0 * 2,
            x1_bytes: x1 * 2,
            y0,
            y1,
            y_row: fill_p010_bytes(x1 - x0, y10),
            uv_x0_bytes: uv_x0 * 2,
            uv_x1_bytes: uv_x1 * 2,
            uv_y0,
            uv_y1,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clocked;
    use noise_relay::native_video::decoder::hdr;

    fn read_p010_y(frame: &[u8], width: usize, x: usize, y: usize) -> u16 {
        let off = (y * width + x) * 2;
        let raw = u16::from_le_bytes([frame[off], frame[off + 1]]);
        assert_eq!(
            raw & 0x003f,
            0,
            "P010 Y low 6 bits must be zero at ({x},{y})"
        );
        raw >> 6
    }

    fn read_p010_uv(frame: &[u8], width: usize, height: usize, x: usize, y: usize) -> (u16, u16) {
        let y_bytes = width * height * 2;
        let uv_row = y / 2;
        let pair_x = x & !1;
        let off = y_bytes + (uv_row * width + pair_x) * 2;
        let u_raw = u16::from_le_bytes([frame[off], frame[off + 1]]);
        let v_raw = u16::from_le_bytes([frame[off + 2], frame[off + 3]]);
        assert_eq!(u_raw & 0x003f, 0, "P010 U low 6 bits must be zero");
        assert_eq!(v_raw & 0x003f, 0, "P010 V low 6 bits must be zero");
        (u_raw >> 6, v_raw >> 6)
    }

    #[test]
    fn pq_oetf_and_bt2020_limited_match_standards() {
        assert_eq!(pq_nits_to_limited_y10(0.0), LUMA_MIN_10);
        assert_eq!(pq_nits_to_limited_y10(10_000.0), LUMA_MAX_10);

        let expected = [119u16, 195, 509, 573, 636, 723];
        for (nits, want) in PATCH_NITS_ASCENDING.into_iter().zip(expected) {
            let code = pq_nits_to_limited_y10(nits);
            assert_eq!(
                code, want,
                "PQ 10-bit limited code mismatch for {nits} nits"
            );
            assert_eq!(
                code,
                hdr::pq_code(nits).round() as u16,
                "source and decoder PQ math must agree for {nits} nits"
            );
            let packed = p010_sample(code);
            assert_eq!(packed & 0x003f, 0);
            assert_eq!(packed >> 6, code);
        }

        // BT.2020 NCL limited 10-bit studio primaries and neutral gray.
        assert_eq!(pq_rgb10_to_bt2020_limited(0, 0, 0), (64, 512, 512));
        assert_eq!(
            pq_rgb10_to_bt2020_limited(1023, 1023, 1023),
            (940, 512, 512)
        );
        assert_eq!(pq_rgb10_to_bt2020_limited(512, 512, 512).1, 512);
        assert_eq!(pq_rgb10_to_bt2020_limited(512, 512, 512).2, 512);
        assert_eq!(pq_rgb10_to_bt2020_limited(1023, 0, 0), (294, 387, 960));
        assert_eq!(pq_rgb10_to_bt2020_limited(0, 1023, 0), (658, 189, 100));
        assert_eq!(pq_rgb10_to_bt2020_limited(0, 0, 1023), (116, 960, 476));
    }

    #[test]
    fn rejects_invalid_scene_and_dimensions() {
        assert!(HdrScene::new(0, 640, 360).is_err());
        assert!(HdrScene::new(3, 640, 360).is_err());
        assert!(HdrScene::new(1, 641, 360).is_err());
        assert!(HdrScene::new(1, 640, 361).is_err());
        assert!(HdrScene::new(1, 0, 0).is_err());
        assert!(HdrScene::new(1, 64, 36).is_err());
        assert!(HdrScene::new(1, 80, 34).is_err());
        assert!(HdrScene::new(1, 4098, 2160).is_err());
        assert!(HdrScene::new(1, 3840, 2162).is_err());
        assert!(HdrScene::new(1, MIN_WIDTH, MIN_HEIGHT).is_ok());
    }

    #[test]
    fn marker_and_patches_match_decoder_sample_points_across_resolutions() {
        let zero_code = pq_nits_to_limited_y10(MARKER_ZERO_NITS);
        let one_code = pq_nits_to_limited_y10(MARKER_ONE_NITS);
        assert_eq!((zero_code, one_code), (195, 636));

        for (width, height) in [
            (MIN_WIDTH, MIN_HEIGHT),
            (640, 360),
            (1280, 720),
            (1920, 1080),
            (3840, 2160),
        ] {
            let points = hdr::sample_points((width as u32, height as u32));
            for scene_id in [1u8, 2u8] {
                let mut scene = HdrScene::new(scene_id, width, height).expect("valid HDR scene");
                let mut expected_patches = [119u16, 195, 509, 573, 636, 723];
                if scene_id == 2 {
                    expected_patches.reverse();
                }
                let seqs: &[u32] = if width >= 1920 {
                    &[0, 1, 65_535]
                } else {
                    &[0, 1, 17, 255, 18_000, 65_535, 65_536]
                };
                for &seq in seqs {
                    let frame = scene.render(seq);
                    assert_eq!(frame.len(), width * height * 3);

                    let mut word = 0u32;
                    for &(mx, my) in &points[..MARKER_CELLS] {
                        let y10 = read_p010_y(frame, width, mx as usize, my as usize);
                        let bit = if y10 == one_code {
                            1
                        } else {
                            assert_eq!(y10, zero_code, "unexpected marker luma at ({mx},{my})");
                            0
                        };
                        assert_eq!(
                            read_p010_uv(frame, width, height, mx as usize, my as usize),
                            (CHROMA_NEUTRAL_10, CHROMA_NEUTRAL_10)
                        );
                        word = (word << 1) | bit;
                    }
                    assert_eq!(
                        clocked::decode_marker_word(word),
                        Some((scene_id, u32::from(seq as u16)))
                    );

                    for (i, &(px, py)) in points[MARKER_CELLS..].iter().enumerate() {
                        let y10 = read_p010_y(frame, width, px as usize, py as usize);
                        assert_eq!(
                            y10, expected_patches[i],
                            "patch {i} luma mismatch at ({px},{py}) on {width}x{height} scene {scene_id}"
                        );
                        assert_eq!(
                            read_p010_uv(frame, width, height, px as usize, py as usize),
                            (CHROMA_NEUTRAL_10, CHROMA_NEUTRAL_10)
                        );
                    }

                    // Verify full tile corners at reference and 4K resolutions.
                    if (width, height) == (640, 360) || (width, height) == (3840, 2160) {
                        let scale = width / REF_WIDTH;
                        for (i, &want) in expected_patches.iter().enumerate() {
                            let x0 = (PATCH_REF_X0_BASE + PATCH_REF_X_STRIDE * i) * scale;
                            let x1 = x0 + PATCH_REF_WIDTH * scale - 1;
                            let y0 = PATCH_REF_Y0 * scale;
                            let y1 = PATCH_REF_Y1 * scale - 1;
                            for &(cx, cy) in &[(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
                                assert_eq!(read_p010_y(frame, width, cx, cy), want);
                                assert_eq!(
                                    read_p010_uv(frame, width, height, cx, cy),
                                    (CHROMA_NEUTRAL_10, CHROMA_NEUTRAL_10)
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn p010_limited_range_three_channel_color_and_motion() {
        let (width, height) = (640, 360);
        let y_bytes = width * height * 2;
        let moving_y_start = PATCH_REF_Y1 * width * 2;

        let mut scene1_a = HdrScene::new(1, width, height).expect("scene 1a");
        let mut scene1_b = HdrScene::new(1, width, height).expect("scene 1b");
        let mut scene2 = HdrScene::new(2, width, height).expect("scene 2");

        let ptr0 = scene1_a.render(0).as_ptr();
        let s1_seq0 = scene1_a.render(0).to_vec();
        let ptr1 = scene1_a.render(1).as_ptr();
        assert_eq!(ptr0, ptr1, "render must reuse its preallocated P010 buffer");
        let s1_seq1 = scene1_a.render(1).to_vec();
        let s1_seq17_seq = scene1_a.render(17).to_vec();
        let s1_seq17_direct = scene1_b.render(17).to_vec();
        assert_eq!(s1_seq17_seq, s1_seq17_direct);
        let s2_seq0 = scene2.render(0).to_vec();

        // Limited-range 10-bit bounds, P010 alignment, and wide 3-channel HDR span.
        for (label, frame) in [("scene1", &s1_seq0), ("scene2", &s2_seq0)] {
            let (mut y_min, mut y_max) = (u16::MAX, 0u16);
            for sample in frame[..y_bytes].chunks_exact(2) {
                let raw = u16::from_le_bytes([sample[0], sample[1]]);
                assert_eq!(raw & 0x003f, 0);
                let y = raw >> 6;
                assert!(
                    (LUMA_MIN_10..=LUMA_MAX_10).contains(&y),
                    "{label} luma {y} outside limited 10-bit PQ range"
                );
                y_min = y_min.min(y);
                y_max = y_max.max(y);
            }
            assert!(
                y_max - y_min > 450,
                "{label} insufficient HDR luma range: {y_min}..={y_max}"
            );

            let (mut u_min, mut u_max) = (u16::MAX, 0u16);
            let (mut v_min, mut v_max) = (u16::MAX, 0u16);
            for pair in frame[y_bytes..].chunks_exact(4) {
                let u_raw = u16::from_le_bytes([pair[0], pair[1]]);
                let v_raw = u16::from_le_bytes([pair[2], pair[3]]);
                assert_eq!(u_raw & 0x003f, 0);
                assert_eq!(v_raw & 0x003f, 0);
                let (u, v) = (u_raw >> 6, v_raw >> 6);
                assert!(
                    (CHROMA_MIN_10..=CHROMA_MAX_10).contains(&u)
                        && (CHROMA_MIN_10..=CHROMA_MAX_10).contains(&v),
                    "{label} chroma ({u},{v}) outside limited 10-bit range"
                );
                u_min = u_min.min(u);
                u_max = u_max.max(u);
                v_min = v_min.min(v);
                v_max = v_max.max(v);
            }
            assert!(
                u_max - u_min > 200,
                "{label} insufficient U chroma span: {u_min}..={u_max}"
            );
            assert!(
                v_max - v_min > 200,
                "{label} insufficient V chroma span: {v_min}..={v_max}"
            );
        }

        // Frame-to-frame motion across the active area below the patches.
        let moving_samples = (y_bytes - moving_y_start) / 2;
        let moved_y = s1_seq0[moving_y_start..y_bytes]
            .chunks_exact(2)
            .zip(s1_seq1[moving_y_start..y_bytes].chunks_exact(2))
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            moved_y > moving_samples * 8 / 10,
            "expected widespread frame-to-frame HDR luma motion, got {moved_y}/{moving_samples}"
        );

        // Scene 1 and scene 2 must be visibly distinct on both Y and UV.
        let diff_y = s1_seq0[moving_y_start..y_bytes]
            .chunks_exact(2)
            .zip(s2_seq0[moving_y_start..y_bytes].chunks_exact(2))
            .filter(|(a, b)| a != b)
            .count();
        let diff_uv = s1_seq0[y_bytes..]
            .chunks_exact(2)
            .zip(s2_seq0[y_bytes..].chunks_exact(2))
            .filter(|(a, b)| a != b)
            .count();
        let total_uv_samples = (s1_seq0.len() - y_bytes) / 2;
        assert!(
            diff_y > moving_samples * 8 / 10,
            "expected distinct Y content across HDR scenes, got {diff_y}/{moving_samples}"
        );
        assert!(
            diff_uv > total_uv_samples * 7 / 10,
            "expected distinct UV content across HDR scenes, got {diff_uv}/{total_uv_samples}"
        );
    }
}
