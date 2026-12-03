use anyhow::{Result, ensure};
use mini_cuda::{CUcontext, CUresult, DriverApi};
use std::ptr;

pub(super) fn check(code: CUresult, operation: &str) -> Result<()> {
    ensure!(
        code == CUresult::CUDA_SUCCESS,
        "{operation} returned CUDA error {}",
        code.0
    );
    Ok(())
}

/// Windows DXGI identifier for the same CUDA ordinal used by the encoder.
#[cfg(feature = "windows-capture")]
pub(crate) fn adapter_luid() -> Result<i64> {
    let api = mini_cuda::require_driver()?;
    let mut device = 0;
    let mut luid = [0; 8];
    let mut mask = 0;
    unsafe {
        check((api.cuInit)(0), "cuInit")?;
        check((api.cuDeviceGet)(&mut device, 0), "cuDeviceGet")?;
        check(
            (api.cuDeviceGetLuid)(luid.as_mut_ptr(), &mut mask, device),
            "cuDeviceGetLuid",
        )?;
    }
    Ok(i64::from_le_bytes(luid))
}

pub(super) struct Primary {
    pub(super) api: &'static DriverApi,
    device: i32,
    pub(super) handle: CUcontext,
}

impl Primary {
    pub(super) fn retain() -> Result<Self> {
        let api = mini_cuda::require_driver()?;
        ensure!(
            api.cuDevicePrimaryCtxRelease_v2.is_some(),
            "CUDA driver lacks primary context release"
        );
        let mut device = 0;
        let mut handle = ptr::null_mut();
        // The driver writes one scalar or handle into each out parameter.
        unsafe {
            check((api.cuInit)(0), "cuInit")?;
            check((api.cuDeviceGet)(&mut device, 0), "cuDeviceGet")?;
            check(
                (api.cuDevicePrimaryCtxRetain)(&mut handle, device),
                "cuDevicePrimaryCtxRetain",
            )?;
        }
        Ok(Self {
            api,
            device,
            handle,
        })
    }

    pub(super) fn enter(&self) -> Result<Current> {
        check(
            unsafe { (self.api.cuCtxPushCurrent)(self.handle) },
            "cuCtxPushCurrent",
        )?;
        Ok(Current(self.api))
    }
}

impl Drop for Primary {
    fn drop(&mut self) {
        if let Some(release) = &self.api.cuDevicePrimaryCtxRelease_v2 {
            unsafe {
                release(self.device);
            }
        }
    }
}

pub(super) struct Current(&'static DriverApi);
impl Drop for Current {
    fn drop(&mut self) {
        let mut previous = ptr::null_mut();
        unsafe {
            (self.0.cuCtxPopCurrent)(&mut previous);
        }
    }
}
