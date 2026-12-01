use std::{ffi::c_void, ptr};

use anyhow::Result;
use mini_cuda::{CUdeviceptr, CUfunction, CUmodule, CUstream, DriverApi};

use super::{super::cuda::check, HdrBlockProfile};

static PTX: &str = concat!(include_str!("flat_blocks.ptx"), "\0");

/// One signed NVENC QP offset per 64x64 AV1 superblock. The session creates,
/// uses and releases these resources with its CUDA context current.
pub(super) struct FlatBlocks {
    api: &'static DriverApi,
    module: CUmodule,
    kernel: CUfunction,
    device_map: CUdeviceptr,
    host_map: Vec<i8>,
    width: u32,
    height: u32,
    pub(super) profile: HdrBlockProfile,
}

impl FlatBlocks {
    pub(super) fn new(
        api: &'static DriverApi,
        width: u32,
        height: u32,
        profile: HdrBlockProfile,
    ) -> Result<Self> {
        let mut blocks = Self {
            api,
            width,
            height,
            profile,
            module: ptr::null_mut(),
            kernel: ptr::null_mut(),
            device_map: 0,
            host_map: vec![0; (width.div_ceil(64) * height.div_ceil(64)) as usize],
        };
        // Handles are initially null. Drop runs under this same context on a
        // partial constructor error.
        unsafe {
            check(
                (api.cuModuleLoadData)(&mut blocks.module, PTX.as_ptr().cast()),
                "load flat-block kernel",
            )?;
            check(
                (api.cuModuleGetFunction)(
                    &mut blocks.kernel,
                    blocks.module,
                    c"flat_blocks".as_ptr(),
                ),
                "get flat-block kernel",
            )?;
            check(
                (api.cuMemAlloc_v2)(&mut blocks.device_map, blocks.host_map.len()),
                "allocate AV1 block map",
            )?;
        }
        Ok(blocks)
    }

    pub(super) fn analyze(
        &mut self,
        surface: CUdeviceptr,
        pitch: u32,
        stream: CUstream,
    ) -> Result<()> {
        fn arg<T>(value: &T) -> *mut c_void {
            ptr::from_ref(value).cast_mut().cast()
        }
        let texture_offset = self.profile.texture_offset();
        let mut args = [
            arg(&surface),
            arg(&pitch),
            arg(&self.width),
            arg(&self.height),
            arg(&self.device_map),
            arg(&texture_offset),
        ];
        // The surface's writer and NVENC use this stream. Finish the small
        // readback here; NVENC consumes the host map in the picture submission.
        unsafe {
            check(
                (self.api.cuLaunchKernel)(
                    self.kernel,
                    self.width.div_ceil(64),
                    self.height.div_ceil(64),
                    1,
                    16,
                    1,
                    1,
                    0,
                    stream,
                    args.as_mut_ptr(),
                    ptr::null_mut(),
                ),
                "analyze AV1 blocks",
            )?;
            check(
                (self.api.cuStreamSynchronize)(stream),
                "finish AV1 block analysis",
            )?;
            check(
                (self.api.cuMemcpyDtoH_v2)(
                    self.host_map.as_mut_ptr().cast(),
                    self.device_map,
                    self.host_map.len(),
                ),
                "read AV1 block map",
            )?;
        }
        Ok(())
    }

    pub(super) fn offsets(&mut self) -> &mut [i8] {
        &mut self.host_map
    }
}

impl Drop for FlatBlocks {
    fn drop(&mut self) {
        unsafe {
            if self.device_map != 0 {
                (self.api.cuMemFree_v2)(self.device_map);
            }
            if !self.module.is_null() {
                (self.api.cuModuleUnload)(self.module);
            }
        }
    }
}
