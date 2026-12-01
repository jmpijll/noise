//! Matched, native-resolution NV12 samples for the generated-window benchmark.
use super::cuda::check;
use anyhow::{Result, ensure};
use mini_cuda::DriverApi;

const COLS: usize = 4;
const ROWS: usize = 4;
const SPAN: usize = 64;
pub const PLANE_BYTES: usize = COLS * ROWS * SPAN;

pub fn due(id: u32, fps: u32) -> bool {
    id.is_multiple_of(fps.div_ceil(4).max(1))
}

// Select a different line segment in each of 16 equal spatial strata each
// sample. Stay below the ID strip and align to the NV12 chroma grid.
fn position(w: usize, h: usize, id: u32, index: usize) -> (usize, usize) {
    let top = h.div_ceil(16).next_multiple_of(2);
    let cell_w = w / COLS;
    let cell_h = (h - top) / ROWS;
    let mut bits = id.wrapping_mul(0x9e37_79b9) ^ (index as u32).wrapping_mul(0x85eb_ca6b);
    bits ^= bits >> 16;
    bits = bits.wrapping_mul(0x7feb_352d);
    bits ^= bits >> 15;
    let x = (index % COLS) * cell_w + bits as usize % (cell_w - SPAN + 1);
    let y = top + (index / COLS) * cell_h + (bits >> 16) as usize % cell_h;
    (x & !1, y & !1)
}

/// The caller keeps a synchronized full-resolution NV12 surface mapped in
/// the current CUDA context until both its Y and UV planes have been read.
pub(super) unsafe fn read(
    api: &DriverApi,
    pointer: u64,
    pitch: usize,
    size: (u32, u32),
    id: u32,
) -> Result<Vec<u8>> {
    let (w, h) = (size.0 as usize, size.1 as usize);
    ensure!(
        pointer != 0 && pitch >= w && (256..=4096).contains(&w) && (32..=2160).contains(&h),
        "invalid quality sample surface"
    );
    let mut result = vec![0; 2 * PLANE_BYTES];
    for index in 0..COLS * ROWS {
        let (x, y) = position(w, h, id, index);
        for (plane, row) in [y, h + y / 2].into_iter().enumerate() {
            let offset = plane * PLANE_BYTES + index * SPAN;
            let dst = result[offset..offset + SPAN].as_mut_ptr();
            check(
                unsafe {
                    (api.cuMemcpyDtoH_v2)(dst.cast(), pointer + (pitch * row + x) as u64, SPAN)
                },
                "cuMemcpyDtoH(quality sample)",
            )?;
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sample_sites_cover_the_picture_and_exclude_the_marker() {
        for (w, h) in [(320, 240), (1280, 720), (3840, 2160)] {
            for id in [0, 30, 900, 1200, 2442] {
                for i in 0..COLS * ROWS {
                    let (x, y) = position(w, h, id, i);
                    assert!(x + SPAN <= w && y < h && y >= h / 16);
                    assert_eq!((x % 2, y % 2), (0, 0));
                    assert_eq!(x / (w / COLS), i % COLS);
                }
            }
        }
        assert_eq!((0..120).filter(|&i| due(i, 120)).count(), 4);
    }
}
