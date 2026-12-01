//! GPU compositor for [`HdrScene`]: the same precalculated background, sprite,
//! patch and marker pixels, composed by one kernel (`gpu.cu`) straight into a
//! pitched P010 CUDA surface (e.g. an NVENC input), bit-exact with
//! [`HdrScene::render`].
//!
//! Surface layout: `height` luma rows followed directly by `height / 2`
//! interleaved UV rows, all `pitch` bytes apart.
//!
//! Context: create and render with the encoder's CUDA (primary) context
//! current. The compositor retains that primary context itself, so `Drop` can
//! make it current again and free every device allocation from any thread.

use super::{HdrScene, MARKER_CELLS, PATCH_COUNT, bounce_even_coord, marker_word};
use anyhow::{Result, ensure};
use mini_cuda::{CUcontext, CUdeviceptr, CUfunction, CUmodule, CUresult, DriverApi};
use std::{ffi::c_void, ptr};

const MAX_SPRITES: usize = 4;
static PTX: &str = concat!(include_str!("gpu.ptx"), "\0");

fn check(code: CUresult, operation: &str) -> Result<()> {
    ensure!(
        code == CUresult::CUDA_SUCCESS,
        "{operation} returned CUDA error {}",
        code.0
    );
    Ok(())
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Sprite {
    y: u64,
    uv: u64,
    w: u32,
    h: u32,
    x: u32,
    y0: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Patch {
    row: u64,
    x0: u32,
    x1: u32,
    y0: u32,
    y1: u32,
    uv_x0: u32,
    uv_x1: u32,
    uv_y0: u32,
    uv_y1: u32,
}

/// Mirrors `struct Desc` in gpu.cu field for field.
#[repr(C)]
#[derive(Clone, Copy)]
struct Desc {
    bg_y: u64,
    bg_uv: u64,
    marker_zero: u64,
    marker_one: u64,
    width: u32,
    height: u32,
    scroll_x: u32,
    scroll_y: u32,
    sprite_count: u32,
    marker_height: u32,
    uv_marker_width: u32,
    uv_marker_height: u32,
    word: u32,
    marker_width: u32,
    reserved0: u32,
    reserved1: u32,
    marker_x: [u32; MARKER_CELLS + 1],
    reserved2: u32,
    sprites: [Sprite; MAX_SPRITES],
    patches: [Patch; PATCH_COUNT],
}

const _: () = assert!(std::mem::size_of::<Desc>() == 216 + 32 * MAX_SPRITES + 40 * PATCH_COUNT);

/// Device copies of the scene's static pixels plus the per-frame descriptor.
pub(crate) struct GpuScene {
    api: &'static DriverApi,
    /// Retained primary context (released in Drop), current at creation.
    context: CUcontext,
    device: i32,
    module: CUmodule,
    compose: CUfunction,
    buffers: Vec<CUdeviceptr>,
    desc_device: CUdeviceptr,
    desc: Desc,
    /// Per sprite: origin/velocity in even steps and its size.
    motion: Vec<(usize, i64, usize, i64, usize, usize)>,
    scene: u8,
    width: usize,
    height: usize,
}

/// Same arithmetic as `HdrScene::scroll_offset` (the bit-exact test pins it).
fn scroll_offset(scene: u8, seq: u32, w: usize, h: usize) -> (usize, usize) {
    let seq = seq as usize;
    if scene == 1 {
        (((seq % w) * 8) % w, ((seq % h) * 6) % h)
    } else {
        let raw_x = ((seq % w) * 10) % w;
        let scroll_x = if raw_x == 0 { 0 } else { w - raw_x };
        (scroll_x, ((seq % h) * 8) % h)
    }
}

impl GpuScene {
    /// Upload `scene`'s static pixels. Requires the encoder's primary CUDA
    /// context to be current on this thread.
    pub(crate) fn new(scene: &HdrScene) -> Result<Self> {
        ensure!(
            scene.sprites.len() <= MAX_SPRITES,
            "GPU HDR scene supports at most {MAX_SPRITES} sprites"
        );
        let api = mini_cuda::require_driver()?;
        let release = api
            .cuDevicePrimaryCtxRelease_v2
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("CUDA driver lacks primary context release"))?;
        let mut current: CUcontext = ptr::null_mut();
        let mut device = 0;
        let mut context: CUcontext = ptr::null_mut();
        unsafe {
            check((api.cuCtxGetCurrent)(&mut current), "cuCtxGetCurrent")?;
            ensure!(
                !current.is_null(),
                "GpuScene::new needs a current CUDA context"
            );
            check((api.cuCtxGetDevice)(&mut device), "cuCtxGetDevice")?;
            check(
                (api.cuDevicePrimaryCtxRetain)(&mut context, device),
                "cuDevicePrimaryCtxRetain",
            )?;
            if context != current {
                release(device);
                anyhow::bail!("GpuScene::new needs the device's primary context current");
            }
        }
        let mut gpu = Self {
            api,
            context,
            device,
            module: ptr::null_mut(),
            compose: ptr::null_mut(),
            buffers: Vec::new(),
            desc_device: 0,
            desc: Desc {
                bg_y: 0,
                bg_uv: 0,
                marker_zero: 0,
                marker_one: 0,
                width: scene.width as u32,
                height: scene.height as u32,
                scroll_x: 0,
                scroll_y: 0,
                sprite_count: scene.sprites.len() as u32,
                marker_height: scene.marker_height as u32,
                uv_marker_width: (scene.uv_marker_width_bytes / 2) as u32,
                uv_marker_height: scene.uv_marker_height as u32,
                word: 0,
                marker_width: (scene.marker_width_bytes / 2) as u32,
                reserved0: 0,
                reserved1: 0,
                marker_x: [0; MARKER_CELLS + 1],
                reserved2: 0,
                sprites: [Sprite::default(); MAX_SPRITES],
                patches: [Patch::default(); PATCH_COUNT],
            },
            motion: scene
                .sprites
                .iter()
                .map(|s| {
                    (
                        s.origin_step_x,
                        s.vel_step_x,
                        s.origin_step_y,
                        s.vel_step_y,
                        s.width,
                        s.height,
                    )
                })
                .collect(),
            scene: scene.scene,
            width: scene.width,
            height: scene.height,
        };
        // On error, Drop frees whatever was created (context is current).
        gpu.upload(scene)?;
        Ok(gpu)
    }

    fn alloc_copy(&mut self, bytes: &[u8]) -> Result<u64> {
        let mut device: CUdeviceptr = 0;
        unsafe {
            check(
                (self.api.cuMemAlloc_v2)(&mut device, bytes.len().max(2)),
                "cuMemAlloc",
            )?;
            self.buffers.push(device);
            check(
                (self.api.cuMemcpyHtoD_v2)(device, bytes.as_ptr().cast(), bytes.len()),
                "cuMemcpyHtoD",
            )?;
        }
        Ok(device)
    }

    fn upload(&mut self, scene: &HdrScene) -> Result<()> {
        unsafe {
            check(
                (self.api.cuModuleLoadData)(&mut self.module, PTX.as_ptr().cast()),
                "cuModuleLoadData",
            )?;
            check(
                (self.api.cuModuleGetFunction)(
                    &mut self.compose,
                    self.module,
                    c"compose_p010".as_ptr(),
                ),
                "cuModuleGetFunction",
            )?;
        }
        self.desc.bg_y = self.alloc_copy(&scene.bg_y)?;
        self.desc.bg_uv = self.alloc_copy(&scene.bg_uv)?;
        self.desc.marker_zero = self.alloc_copy(&scene.marker_zero_cell)?;
        self.desc.marker_one = self.alloc_copy(&scene.marker_one_cell)?;
        for (i, &(x0_b, x1_b)) in scene.marker_cells.iter().enumerate() {
            self.desc.marker_x[i] = (x0_b / 2) as u32;
            self.desc.marker_x[i + 1] = (x1_b / 2) as u32;
        }
        for (i, sprite) in scene.sprites.iter().enumerate() {
            let y = self.alloc_copy(&sprite.y)?;
            let uv = self.alloc_copy(&sprite.uv)?;
            self.desc.sprites[i] = Sprite {
                y,
                uv,
                w: sprite.width as u32,
                h: sprite.height as u32,
                x: 0,
                y0: 0,
            };
        }
        for (i, patch) in scene.patches.iter().enumerate() {
            let row = self.alloc_copy(&patch.y_row)?;
            self.desc.patches[i] = Patch {
                row,
                x0: (patch.x0_bytes / 2) as u32,
                x1: (patch.x1_bytes / 2) as u32,
                y0: patch.y0 as u32,
                y1: patch.y1 as u32,
                uv_x0: (patch.uv_x0_bytes / 2) as u32,
                uv_x1: (patch.uv_x1_bytes / 2) as u32,
                uv_y0: patch.uv_y0 as u32,
                uv_y1: patch.uv_y1 as u32,
            };
        }
        let mut device: CUdeviceptr = 0;
        unsafe {
            check(
                (self.api.cuMemAlloc_v2)(&mut device, std::mem::size_of::<Desc>()),
                "cuMemAlloc",
            )?;
        }
        self.buffers.push(device);
        self.desc_device = device;
        Ok(())
    }

    /// Compose frame `seq` into the P010 surface at `surface` and wait for it.
    ///
    /// # Safety
    /// The context current at [`Self::new`] must be current, and `surface`
    /// must be a writable device allocation of at least
    /// `pitch * height * 3 / 2` bytes with `pitch >= width * 2`, not in use
    /// by other work until this returns.
    pub(crate) unsafe fn render(&mut self, seq: u32, surface: u64, pitch: usize) -> Result<()> {
        let (w, h) = (self.width, self.height);
        ensure!(
            pitch >= w * 2 && pitch.is_multiple_of(2) && surface != 0,
            "invalid P010 surface pitch {pitch} for width {w}"
        );
        let (scroll_x, scroll_y) = scroll_offset(self.scene, seq, w, h);
        self.desc.scroll_x = scroll_x as u32;
        self.desc.scroll_y = scroll_y as u32;
        self.desc.word = marker_word(self.scene, seq as u16);
        for (i, &(ox, vx, oy, vy, sw, sh)) in self.motion.iter().enumerate() {
            self.desc.sprites[i].x = bounce_even_coord(ox, vx, seq, (w - sw) / 2) as u32;
            self.desc.sprites[i].y0 = bounce_even_coord(oy, vy, seq, (h - sh) / 2) as u32;
        }
        let rows = (h + h / 2) as u32;
        let (mut desc, mut out, mut pitch) = (self.desc_device, surface, pitch as u64);
        let mut params: [*mut c_void; 3] = [
            ptr::from_mut(&mut desc).cast(),
            ptr::from_mut(&mut out).cast(),
            ptr::from_mut(&mut pitch).cast(),
        ];
        unsafe {
            check(
                (self.api.cuMemcpyHtoD_v2)(
                    self.desc_device,
                    ptr::from_ref(&self.desc).cast(),
                    std::mem::size_of::<Desc>(),
                ),
                "cuMemcpyHtoD",
            )?;
            check(
                (self.api.cuLaunchKernel)(
                    self.compose,
                    (w as u32).div_ceil(32),
                    rows.div_ceil(8),
                    1,
                    32,
                    8,
                    1,
                    0,
                    ptr::null_mut(),
                    params.as_mut_ptr(),
                    ptr::null_mut(),
                ),
                "cuLaunchKernel",
            )?;
            check((self.api.cuCtxSynchronize)(), "cuCtxSynchronize")
        }
    }
}

impl Drop for GpuScene {
    fn drop(&mut self) {
        // Teardown errors are ignored; never panic here.
        unsafe {
            if (self.api.cuCtxPushCurrent)(self.context) == CUresult::CUDA_SUCCESS {
                // Pending work could still read these buffers.
                (self.api.cuCtxSynchronize)();
                for buffer in self.buffers.drain(..) {
                    (self.api.cuMemFree_v2)(buffer);
                }
                if !self.module.is_null() {
                    (self.api.cuModuleUnload)(self.module);
                }
                let mut previous = ptr::null_mut();
                (self.api.cuCtxPopCurrent)(&mut previous);
            }
            if let Some(release) = &self.api.cuDevicePrimaryCtxRelease_v2 {
                release(self.device);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Owns a temporary pitched device surface in the primary context.
    struct Surface {
        api: &'static DriverApi,
        ptr: CUdeviceptr,
    }

    impl Drop for Surface {
        fn drop(&mut self) {
            unsafe {
                (self.api.cuMemFree_v2)(self.ptr);
            }
        }
    }

    /// Makes the device's primary context current for the test, then
    /// restores the previous one and releases it.
    struct Primary {
        api: &'static DriverApi,
        device: i32,
    }

    impl Primary {
        fn enter() -> Result<Self> {
            let api = mini_cuda::require_driver()?;
            let mut context = ptr::null_mut();
            unsafe {
                check((api.cuInit)(0), "cuInit")?;
                check(
                    (api.cuDevicePrimaryCtxRetain)(&mut context, 0),
                    "cuDevicePrimaryCtxRetain",
                )?;
                check((api.cuCtxPushCurrent)(context), "cuCtxPushCurrent")?;
            }
            Ok(Self { api, device: 0 })
        }
    }

    impl Drop for Primary {
        fn drop(&mut self) {
            unsafe {
                let mut previous = ptr::null_mut();
                (self.api.cuCtxPopCurrent)(&mut previous);
                if let Some(release) = &self.api.cuDevicePrimaryCtxRelease_v2 {
                    release(self.device);
                }
            }
        }
    }

    /// Byte-exact CPU vs GPU frames for both scenes at two sizes, in a padded
    /// pitch; the padding must stay untouched and the UV plane must start at
    /// exactly `pitch * height` (checked by a sentinel row after it).
    #[test]
    #[ignore = "requires a CUDA device"]
    fn gpu_compositor_matches_cpu_render_bit_exactly() -> Result<()> {
        let _primary = Primary::enter()?;
        let api = mini_cuda::require_driver()?;
        for (width, height) in [(640usize, 360usize), (3840, 2160)] {
            let pitch = (width * 2).next_multiple_of(512) + 256;
            let rows = height + height / 2 + 1; // one sentinel row
            let mut device: CUdeviceptr = 0;
            unsafe {
                check((api.cuMemAlloc_v2)(&mut device, pitch * rows), "cuMemAlloc")?;
            }
            let surface = Surface { api, ptr: device };
            let sentinel = vec![0xa5u8; pitch * rows];
            let mut readback = vec![0u8; pitch * rows];
            for scene_id in [1u8, 2] {
                let mut cpu = HdrScene::new(scene_id, width, height)?;
                let mut gpu = GpuScene::new(&cpu)?;
                for seq in [0u32, 1, 2, 37, 255, 1000, 65_535, 65_536 + 7] {
                    unsafe {
                        check(
                            (api.cuMemcpyHtoD_v2)(
                                surface.ptr,
                                sentinel.as_ptr().cast(),
                                sentinel.len(),
                            ),
                            "cuMemcpyHtoD",
                        )?;
                        gpu.render(seq, surface.ptr, pitch)?;
                        check(
                            (api.cuMemcpyDtoH_v2)(
                                readback.as_mut_ptr().cast(),
                                surface.ptr,
                                readback.len(),
                            ),
                            "cuMemcpyDtoH",
                        )?;
                    }
                    let frame = cpu.render(seq);
                    let row_bytes = width * 2;
                    for (row, expected) in frame.chunks_exact(row_bytes).enumerate() {
                        let got = &readback[row * pitch..row * pitch + row_bytes];
                        if got != expected {
                            let col = got.iter().zip(expected).position(|(a, b)| a != b).unwrap();
                            anyhow::bail!(
                                "scene {scene_id} {width}x{height} seq {seq}: row {row} byte {col} differs"
                            );
                        }
                        ensure!(
                            readback[row * pitch + row_bytes..(row + 1) * pitch]
                                .iter()
                                .all(|&b| b == 0xa5),
                            "pitch padding written in row {row}"
                        );
                    }
                    ensure!(
                        readback[(rows - 1) * pitch..].iter().all(|&b| b == 0xa5),
                        "rows after the UV plane were written"
                    );
                    // Vertically bounded chroma: every UV row of each patch is
                    // neutral at its centre column (geometry is pinned above).
                    let uv = |r: usize, x: usize| {
                        let at = (height + r) * pitch + x * 2;
                        u16::from_le_bytes([readback[at], readback[at + 1]]) >> 6
                    };
                    for patch in &cpu.patches {
                        let x = ((patch.uv_x0_bytes + patch.uv_x1_bytes) / 4) & !1;
                        for r in patch.uv_y0..patch.uv_y1 {
                            ensure!(uv(r, x) == 512 && uv(r, x + 1) == 512, "patch UV row {r}");
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
