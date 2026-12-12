//! Pure arithmetic shared by the synthetic NV12 and P010 scene generators.

/// Background scroll origin for `seq`, in whole samples: per frame scene 1's
/// origin moves 8 right and 6 down, the others' 10 left and 8 down (wrapping).
/// Both coordinates are even when `w` and `h` are.
#[inline]
pub(crate) fn scroll_offset(track: u8, seq: u32, w: usize, h: usize) -> (usize, usize) {
    let seq = seq as usize;
    let (scroll_x, scroll_y) = if track == 1 {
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

/// Copy `src` into `dest` rotated left by `offset` elements.
#[inline]
pub(crate) fn copy_wrapped_row(dest: &mut [u8], src: &[u8], offset: usize) {
    let split = dest.len() - offset;
    dest[..split].copy_from_slice(&src[offset..]);
    dest[split..].copy_from_slice(&src[..offset]);
}

#[inline]
pub(crate) fn bounce_even_coord(
    origin_step: usize,
    vel_step: i64,
    seq: u32,
    span_steps: usize,
) -> usize {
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
pub(crate) fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}
