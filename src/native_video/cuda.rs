use anyhow::{Result, bail, ensure};
use mini_cuda::{CUcontext, CUresult, DriverApi};
use std::ptr;

/// A helper can exit inside a driver call, before an error can be returned.
/// Only emit fixed stage names in explicitly instrumented test processes.
pub(super) fn startup_stage(name: &'static str) {
    if std::env::var("NOISE_TEST_ENCODER_STAGES").as_deref() == Ok("1") {
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), "encoder_stage={name}");
    }
}

pub(super) fn check(code: CUresult, operation: &str) -> Result<()> {
    if code == CUresult::CUDA_SUCCESS {
        return Ok(());
    }
    match code.name() {
        Some(name) => bail!("{operation} returned CUDA error {} ({name})", code.0),
        None => bail!("{operation} returned CUDA error {}", code.0),
    }
}

/// Windows DXGI identifier for the same CUDA ordinal used by the encoder.
#[cfg(feature = "windows-capture")]
pub(crate) fn adapter_luid() -> Result<i64> {
    startup_stage("cuda_adapter_lookup");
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
        startup_stage("cuda_load");
        let api = mini_cuda::require_driver()?;
        ensure!(
            api.cuDevicePrimaryCtxRelease_v2.is_some(),
            "CUDA driver lacks primary context release"
        );
        let mut device = 0;
        let mut handle = ptr::null_mut();
        // The driver writes one scalar or handle into each out parameter.
        unsafe {
            startup_stage("cuda_init");
            check((api.cuInit)(0), "cuInit")?;
            check((api.cuDeviceGet)(&mut device, 0), "cuDeviceGet")?;
            startup_stage("cuda_retain");
            check(
                (api.cuDevicePrimaryCtxRetain)(&mut handle, device),
                "cuDevicePrimaryCtxRetain",
            )?;
        }
        ensure!(
            !handle.is_null(),
            "cuDevicePrimaryCtxRetain returned a null context"
        );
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_formats_known_and_unknown_cuda_errors_without_masking_code() {
        check(CUresult::CUDA_SUCCESS, "cuInit").unwrap();

        let known = check(CUresult::CUDA_ERROR_OUT_OF_MEMORY, "cuMemAlloc")
            .unwrap_err()
            .to_string();
        assert_eq!(
            known,
            "cuMemAlloc returned CUDA error 2 (CUDA_ERROR_OUT_OF_MEMORY)"
        );

        let unknown = check(CUresult(4242), "cuDevicePrimaryCtxRetain")
            .unwrap_err()
            .to_string();
        assert_eq!(unknown, "cuDevicePrimaryCtxRetain returned CUDA error 4242");
    }
}
