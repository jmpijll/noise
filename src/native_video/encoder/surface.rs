//! Reusable CUDA pitched device surface and NVENC registration/policy helpers.
//!
//! Keeps the `CUDADEVICEPTR` allocation, `nvEncRegisterResource` /
//! `nvEncMapInputResource` lifecycle, optional dedicated IO `CUstream`, and
//! env-overridable input-path / preset policy isolated from the rest of
//! [`super::nvenc`].

use std::os::raw::c_void;
use std::ptr;

use anyhow::{Context, Result, bail, ensure};
use mini_cuda::{CUDA_MEMCPY2D_st, CUdeviceptr, CUmemorytype, CUstream, DriverApi};
use mini_nvcodec::NvencApiVersion;
use mini_nvcodec::guids::{
    NV_ENC_PRESET_P1_GUID, NV_ENC_PRESET_P2_GUID, NV_ENC_PRESET_P3_GUID, NV_ENC_PRESET_P4_GUID,
    NV_ENC_PRESET_P5_GUID,
};
use mini_nvcodec::nvenc_sys::*;

use super::super::cuda;
use super::nvenc::{buffer_format, check_status};
use super::{EncoderConfig, EncoderPreset, InputFormat};

/// NVENC requires 256-byte row pitch alignment for `CUDADEVICEPTR` inputs.
pub(super) const NVENC_CUDA_PITCH_ALIGNMENT: usize = 256;

/// Pixel throughput threshold (3840x2160 @ 120 fps) at or above which `auto`
/// preset selection steps down from P4 to high-throughput P2.
pub(super) const HIGH_THROUGHPUT_PIXEL_RATE: u64 = 3840 * 2160 * 120;

/// Environment variable selecting the NVENC input path (`auto`, `cuda`, `nvenc_buffer`).
pub(super) const INPUT_PATH_ENV: &str = "NOISE_NVENC_INPUT";

/// Environment variable selecting the NVENC preset (`auto`, `p1`, `p2`, `p3`, `p4`, `p5`).
pub(super) const PRESET_ENV: &str = "NOISE_NVENC_PRESET";

/// Policy for choosing between the registered CUDA surface path and the legacy
/// NVENC-allocated input buffer path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InputPathPreference {
    /// Prefer a reusable pitched CUDA surface; fall back to `NvencBuffer` if
    /// allocation or NVENC registration fails.
    Auto,
    /// Require the registered pitched CUDA surface (no silent fallback).
    CudaSurface,
    /// Force the legacy `nvEncCreateInputBuffer` lock/copy/unlock path.
    NvencBuffer,
}

pub(super) fn input_preference_from_env() -> Result<InputPathPreference> {
    let raw = std::env::var(INPUT_PATH_ENV).ok();
    parse_input_preference(raw.as_deref())
}

pub(super) fn parse_input_preference(raw: Option<&str>) -> Result<InputPathPreference> {
    let Some(value) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(InputPathPreference::Auto);
    };
    match value.to_ascii_lowercase().as_str() {
        "auto" => Ok(InputPathPreference::Auto),
        "cuda" | "cuda_surface" => Ok(InputPathPreference::CudaSurface),
        "buffer" | "nvenc_buffer" | "host" => Ok(InputPathPreference::NvencBuffer),
        _ => bail!(
            "invalid {INPUT_PATH_ENV}={value:?}; expected auto, cuda_surface, or nvenc_buffer"
        ),
    }
}

pub(super) fn preset_from_env(config: &EncoderConfig, precise_hdr: bool) -> Result<EncoderPreset> {
    let raw = std::env::var(PRESET_ENV).ok();
    select_preset(config, precise_hdr, raw.as_deref())
}

pub(super) fn select_preset(
    config: &EncoderConfig,
    precise_hdr: bool,
    raw: Option<&str>,
) -> Result<EncoderPreset> {
    let Some(value) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(adaptive_preset(config, precise_hdr));
    };
    match value.to_ascii_lowercase().as_str() {
        "auto" => Ok(adaptive_preset(config, precise_hdr)),
        "p1" => Ok(EncoderPreset::P1),
        "p2" => Ok(EncoderPreset::P2),
        "p3" => Ok(EncoderPreset::P3),
        "p4" => Ok(EncoderPreset::P4),
        "p5" => Ok(EncoderPreset::P5),
        _ => bail!("invalid {PRESET_ENV}={value:?}; expected auto or p1 through p5"),
    }
}

const fn adaptive_preset(config: &EncoderConfig, precise_hdr: bool) -> EncoderPreset {
    let pixel_rate = (config.width as u64)
        .saturating_mul(config.height as u64)
        .saturating_mul(config.fps as u64);
    if !precise_hdr && pixel_rate >= HIGH_THROUGHPUT_PIXEL_RATE {
        EncoderPreset::P2
    } else {
        EncoderPreset::P4
    }
}

pub(super) const fn preset_guid(preset: EncoderPreset) -> GUID {
    match preset {
        EncoderPreset::P1 => NV_ENC_PRESET_P1_GUID,
        EncoderPreset::P2 => NV_ENC_PRESET_P2_GUID,
        EncoderPreset::P3 => NV_ENC_PRESET_P3_GUID,
        EncoderPreset::P4 => NV_ENC_PRESET_P4_GUID,
        EncoderPreset::P5 => NV_ENC_PRESET_P5_GUID,
    }
}

/// Validate a CUDA device surface pitch (in bytes) for NVENC `CUDADEVICEPTR`
/// registration, returning the packed row width in bytes.
pub(super) fn validate_cuda_pitch(pitch: usize, width: u32, format: InputFormat) -> Result<usize> {
    let bytes_per_sample = format.bytes_per_sample();
    let row_bytes = width as usize * bytes_per_sample;
    ensure!(
        pitch >= row_bytes
            && pitch.is_multiple_of(NVENC_CUDA_PITCH_ALIGNMENT)
            && pitch.is_multiple_of(bytes_per_sample)
            && u32::try_from(pitch).is_ok(),
        "CUDA surface pitch {pitch} bytes is invalid for {} row width {row_bytes} bytes ({width} px)",
        format.name()
    );
    Ok(row_bytes)
}

/// One reusable pitched CUDA device surface registered once with NVENC, plus
/// an optional dedicated IO CUDA stream bound with `nvEncSetIOCudaStreams`.
pub(super) struct CudaInput {
    dptr: CUdeviceptr,
    pitch: usize,
    row_bytes: usize,
    total_rows: usize,
    registered: NV_ENC_REGISTERED_PTR,
    /// Non-null when bound to NVENC via `nvEncSetIOCudaStreams`; null means the
    /// legacy default stream is used. Created with flags = 0 (blocking stream)
    /// so work submitted on EITHER this stream OR the legacy default stream
    /// (`NULL`) is ordered before NVENC reads the surface, while two sessions
    /// using their own `cuda_stream()` execute concurrently without serializing.
    stream: CUstream,
}

impl CudaInput {
    /// Allocate a pitched 4:2:0 semi-planar CUDA surface (`height * 3 / 2` rows),
    /// register it once with NVENC, and bind a dedicated IO CUDA stream if the
    /// driver supports `nvEncSetIOCudaStreams`.
    ///
    /// Requires the encoder's CUDA primary context to be current on this thread
    /// and the NVENC session to have already been initialized.
    pub(super) fn allocate_and_register(
        cuda_api: &DriverApi,
        nvenc_api: &NV_ENCODE_API_FUNCTION_LIST,
        encoder: *mut c_void,
        rung: NvencApiVersion,
        width: u32,
        height: u32,
        format: InputFormat,
    ) -> Result<Self> {
        let register_fn = nvenc_api
            .nvEncRegisterResource
            .context("driver lacks nvEncRegisterResource")?;
        ensure!(
            nvenc_api.nvEncUnregisterResource.is_some()
                && nvenc_api.nvEncMapInputResource.is_some()
                && nvenc_api.nvEncUnmapInputResource.is_some(),
            "driver lacks NVENC external-resource map/unregister functions"
        );

        let row_bytes = width as usize * format.bytes_per_sample();
        let total_rows = height as usize * 3 / 2;
        let (dptr, pitch) =
            allocate_pitched_surface(cuda_api, width, row_bytes, total_rows, format)?;

        // SAFETY: zero is valid for `NV_ENC_REGISTER_RESOURCE`; required fields set below.
        let mut reg: Box<NV_ENC_REGISTER_RESOURCE> = Box::new(unsafe { std::mem::zeroed() });
        reg.version = rung.register_resource_ver();
        reg.resourceType = NV_ENC_INPUT_RESOURCE_TYPE::CUDADEVICEPTR;
        reg.width = width;
        reg.height = height;
        reg.pitch = pitch as u32;
        reg.subResourceIndex = 0;
        reg.resourceToRegister = dptr as usize as *mut c_void;
        reg.bufferFormat = buffer_format(format);
        reg.bufferUsage = NV_ENC_BUFFER_USAGE::INPUT_IMAGE;

        // SAFETY: valid initialized encoder and valid CUDA device allocation in
        // the active primary context.
        let status = unsafe { register_fn(encoder, &mut *reg) };
        if let Err(err) = check_status(nvenc_api, encoder, status, "nvEncRegisterResource") {
            // SAFETY: `dptr` was just allocated and failed registration.
            unsafe {
                (cuda_api.cuMemFree_v2)(dptr);
            }
            return Err(err);
        }
        if reg.registeredResource.is_null() {
            // SAFETY: `dptr` was allocated and registration returned null handle.
            unsafe {
                (cuda_api.cuMemFree_v2)(dptr);
            }
            bail!("nvEncRegisterResource returned a null handle");
        }

        // Bind a dedicated IO stream only AFTER registration succeeds so a
        // fallback to `NvencBuffer` never leaves a stale stream bound in NVENC.
        let stream = bind_io_stream(cuda_api, nvenc_api, encoder);

        Ok(Self {
            dptr,
            pitch,
            row_bytes,
            total_rows,
            registered: reg.registeredResource,
            stream,
        })
    }

    pub(super) fn dptr(&self) -> CUdeviceptr {
        self.dptr
    }

    pub(super) fn pitch(&self) -> usize {
        self.pitch
    }

    pub(super) fn registered(&self) -> NV_ENC_REGISTERED_PTR {
        self.registered
    }

    pub(super) fn stream(&self) -> CUstream {
        self.stream
    }

    /// Upload a packed `NV12` or `P010` host buffer directly into this pitched
    /// CUDA surface on `self.stream`. Requires the owning CUDA context to be
    /// current.
    pub(super) fn upload_packed(&self, cuda_api: &DriverApi, frame: &[u8]) -> Result<()> {
        debug_assert_eq!(frame.len(), self.row_bytes * self.total_rows);
        if self.pitch == self.row_bytes {
            // Fast path when row pitch equals packed width (e.g. 3840x2160 P010
            // has row_bytes == 7680 == 15 * 512): one flat async DMA copy.
            // SAFETY: `dptr` holds `pitch * total_rows == frame.len()` bytes.
            cuda::check(
                unsafe {
                    (cuda_api.cuMemcpyHtoDAsync_v2)(
                        self.dptr,
                        frame.as_ptr().cast(),
                        frame.len(),
                        self.stream,
                    )
                },
                "cuMemcpyHtoDAsync_v2",
            )
        } else {
            let copy = CUDA_MEMCPY2D_st {
                srcXInBytes: 0,
                srcY: 0,
                srcMemoryType: CUmemorytype::CU_MEMORYTYPE_HOST,
                srcHost: frame.as_ptr().cast(),
                srcDevice: 0,
                srcArray: ptr::null_mut(),
                srcPitch: self.row_bytes,
                dstXInBytes: 0,
                dstY: 0,
                dstMemoryType: CUmemorytype::CU_MEMORYTYPE_DEVICE,
                dstHost: ptr::null_mut(),
                dstDevice: self.dptr,
                dstArray: ptr::null_mut(),
                dstPitch: self.pitch,
                WidthInBytes: self.row_bytes,
                Height: self.total_rows,
            };
            // SAFETY: `frame` holds `row_bytes * total_rows` bytes and `dptr`
            // holds `pitch * total_rows` bytes with `row_bytes <= pitch`.
            cuda::check(
                unsafe { (cuda_api.cuMemcpy2DAsync_v2)(&copy, self.stream) },
                "cuMemcpy2DAsync_v2",
            )
        }
    }

    /// Drain `self.stream` (used on error paths after an async host-to-device
    /// upload so the driver cannot touch the caller's host buffer after return).
    pub(super) fn sync_stream(&self, cuda_api: &DriverApi) {
        // SAFETY: `self.stream` is either null (default stream) or owned by this surface.
        unsafe {
            let _ = (cuda_api.cuStreamSynchronize)(self.stream);
        }
    }

    /// Unregister the NVENC external resource handle. Must run BEFORE
    /// `nvEncDestroyEncoder` and BEFORE [`Self::free_cuda`].
    pub(super) fn unregister(
        &mut self,
        nvenc_api: &NV_ENCODE_API_FUNCTION_LIST,
        encoder: *mut c_void,
    ) {
        if !self.registered.is_null() {
            let handle = std::mem::replace(&mut self.registered, ptr::null_mut());
            if let Some(call) = nvenc_api.nvEncUnregisterResource {
                // SAFETY: handle was registered on `encoder` and is not mapped.
                unsafe {
                    call(encoder, handle);
                }
            }
        }
    }

    /// Free the CUDA surface allocation and dedicated IO stream. Must run
    /// AFTER `nvEncDestroyEncoder` with the owning CUDA context current.
    pub(super) fn free_cuda(&mut self, cuda_api: &DriverApi) {
        if self.dptr != 0 {
            let dptr = std::mem::replace(&mut self.dptr, 0);
            // SAFETY: `dptr` was allocated by `cuMemAllocPitch` or `cuMemAlloc_v2`
            // in this context and unregistered from NVENC.
            unsafe {
                let _ = (cuda_api.cuMemFree_v2)(dptr);
            }
        }
        if !self.stream.is_null() {
            let stream = std::mem::replace(&mut self.stream, ptr::null_mut());
            // SAFETY: `stream` was created by `cuStreamCreate` in this context
            // and the NVENC session referencing it has been destroyed.
            unsafe {
                let _ = (cuda_api.cuStreamDestroy_v2)(stream);
            }
        }
    }
}

/// RAII guard for a mapped NVENC input resource. Guarantees
/// `nvEncUnmapInputResource` runs even on early error or unwind, without
/// holding a Rust borrow on `Session`.
pub(super) struct MappedInput {
    encoder: *mut c_void,
    handle: NV_ENC_INPUT_PTR,
    buffer_fmt: NV_ENC_BUFFER_FORMAT,
    unmap_fn: PNVENCUNMAPINPUTRESOURCE,
}

impl MappedInput {
    pub(super) fn map(
        nvenc_api: &NV_ENCODE_API_FUNCTION_LIST,
        encoder: *mut c_void,
        rung: NvencApiVersion,
        registered: NV_ENC_REGISTERED_PTR,
        expected_format: NV_ENC_BUFFER_FORMAT,
    ) -> Result<Self> {
        let map_fn = nvenc_api
            .nvEncMapInputResource
            .context("driver lacks nvEncMapInputResource")?;
        let unmap_fn = nvenc_api.nvEncUnmapInputResource;
        ensure!(unmap_fn.is_some(), "driver lacks nvEncUnmapInputResource");

        // SAFETY: zero is valid; required fields set below.
        let mut params: Box<NV_ENC_MAP_INPUT_RESOURCE> = Box::new(unsafe { std::mem::zeroed() });
        params.version = rung.map_input_resource_ver();
        params.registeredResource = registered;

        // SAFETY: `registered` belongs to `encoder` and is not currently mapped.
        let status = unsafe { map_fn(encoder, &mut *params) };
        check_status(nvenc_api, encoder, status, "nvEncMapInputResource")?;
        if params.mappedResource.is_null() {
            bail!("nvEncMapInputResource returned a null handle");
        }
        let buffer_fmt = if params.mappedBufferFmt == NV_ENC_BUFFER_FORMAT::UNDEFINED {
            expected_format
        } else {
            params.mappedBufferFmt
        };
        Ok(Self {
            encoder,
            handle: params.mappedResource,
            buffer_fmt,
            unmap_fn,
        })
    }

    pub(super) fn handle(&self) -> NV_ENC_INPUT_PTR {
        self.handle
    }

    pub(super) fn buffer_fmt(&self) -> NV_ENC_BUFFER_FORMAT {
        self.buffer_fmt
    }

    pub(super) fn unmap(mut self, nvenc_api: &NV_ENCODE_API_FUNCTION_LIST) -> Result<()> {
        let handle = std::mem::replace(&mut self.handle, ptr::null_mut());
        if handle.is_null() {
            return Ok(());
        }
        let unmap_fn = self
            .unmap_fn
            .context("driver lacks nvEncUnmapInputResource")?;
        // SAFETY: `handle` was mapped above and has not been unmapped yet.
        let status = unsafe { unmap_fn(self.encoder, handle) };
        check_status(nvenc_api, self.encoder, status, "nvEncUnmapInputResource")
    }
}

impl Drop for MappedInput {
    fn drop(&mut self) {
        if !self.handle.is_null()
            && let Some(unmap_fn) = self.unmap_fn
        {
            // SAFETY: best-effort cleanup on error/unwind.
            unsafe {
                unmap_fn(self.encoder, self.handle);
            }
            self.handle = ptr::null_mut();
        }
    }
}

fn allocate_pitched_surface(
    cuda_api: &DriverApi,
    width: u32,
    row_bytes: usize,
    total_rows: usize,
    format: InputFormat,
) -> Result<(CUdeviceptr, usize)> {
    let mut dptr: CUdeviceptr = 0;
    let mut pitch: usize = 0;
    // SAFETY: context is current; out-parameters are valid. `element_size = 16`
    // is the widest valid alignment hint for `cuMemAllocPitch`.
    cuda::check(
        unsafe { (cuda_api.cuMemAllocPitch)(&mut dptr, &mut pitch, row_bytes, total_rows, 16) },
        "cuMemAllocPitch",
    )?;
    if validate_cuda_pitch(pitch, width, format).is_ok() {
        return Ok((dptr, pitch));
    }

    // Defensive fallback if a driver ever returns a sub-256-byte pitch:
    // `cuMemAlloc_v2` returns 256-byte-aligned base addresses on NVIDIA GPUs.
    // SAFETY: `dptr` was just allocated by `cuMemAllocPitch`.
    unsafe {
        let _ = (cuda_api.cuMemFree_v2)(dptr);
    }
    let aligned_pitch = row_bytes.next_multiple_of(NVENC_CUDA_PITCH_ALIGNMENT);
    validate_cuda_pitch(aligned_pitch, width, format)?;
    let byte_size = aligned_pitch
        .checked_mul(total_rows)
        .context("CUDA surface allocation size overflow")?;
    let mut linear_dptr: CUdeviceptr = 0;
    // SAFETY: context is current; out-parameter is valid.
    cuda::check(
        unsafe { (cuda_api.cuMemAlloc_v2)(&mut linear_dptr, byte_size) },
        "cuMemAlloc_v2",
    )?;
    Ok((linear_dptr, aligned_pitch))
}

fn bind_io_stream(
    cuda_api: &DriverApi,
    nvenc_api: &NV_ENCODE_API_FUNCTION_LIST,
    encoder: *mut c_void,
) -> CUstream {
    let Some(set_streams) = nvenc_api.nvEncSetIOCudaStreams else {
        return ptr::null_mut();
    };
    let mut stream: CUstream = ptr::null_mut();
    // Flags = 0 (default blocking stream): concurrent with other explicit
    // streams, yet implicitly synchronized with the legacy default stream
    // (`NULL`) so caller kernels launched on `NULL` are still race-free.
    // SAFETY: context is current; out-parameter is valid.
    let created = unsafe { (cuda_api.cuStreamCreate)(&mut stream, 0) };
    if created != mini_cuda::CUresult::CUDA_SUCCESS || stream.is_null() {
        return ptr::null_mut();
    }
    // Note: `nvEncSetIOCudaStreams` takes pointers *to* `CUstream` (`CUstream*`).
    let mut in_stream = stream;
    let mut out_stream = stream;
    // SAFETY: initialized encoder and valid pointer-to-`CUstream` arguments.
    let status = unsafe {
        set_streams(
            encoder,
            ptr::from_mut(&mut in_stream).cast(),
            ptr::from_mut(&mut out_stream).cast(),
        )
    };
    if status == NVENCSTATUS::SUCCESS {
        stream
    } else {
        // SAFETY: NVENC rejected the stream binding; release our stream.
        unsafe {
            let _ = (cuda_api.cuStreamDestroy_v2)(stream);
        }
        ptr::null_mut()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(width: u32, height: u32, fps: u32) -> EncoderConfig {
        EncoderConfig {
            width,
            height,
            fps,
            kbps: 25_000,
            gop: 60,
        }
    }

    #[test]
    fn adaptive_preset_uses_p2_at_or_above_4k120_and_p4_below() {
        assert_eq!(
            select_preset(&cfg(1920, 1080, 60), false, None).unwrap(),
            EncoderPreset::P4
        );
        assert_eq!(
            select_preset(&cfg(3840, 2160, 60), false, None).unwrap(),
            EncoderPreset::P4
        );
        assert_eq!(
            select_preset(&cfg(3840, 2160, 119), false, None).unwrap(),
            EncoderPreset::P4
        );
        assert_eq!(
            select_preset(&cfg(3840, 2160, 120), false, None).unwrap(),
            EncoderPreset::P2
        );
        assert_eq!(
            select_preset(&cfg(4096, 2160, 120), false, Some("auto")).unwrap(),
            EncoderPreset::P2
        );
    }

    #[test]
    fn preset_override_parses_explicit_values_and_rejects_unknown() {
        let uhd120 = cfg(3840, 2160, 120);
        assert_eq!(
            select_preset(&uhd120, false, Some("p4")).unwrap(),
            EncoderPreset::P4
        );
        assert_eq!(
            select_preset(&uhd120, false, Some("P1")).unwrap(),
            EncoderPreset::P1
        );
        assert_eq!(
            select_preset(&uhd120, false, Some(" p2 ")).unwrap(),
            EncoderPreset::P2
        );
        assert_eq!(
            select_preset(&uhd120, false, Some("p3")).unwrap(),
            EncoderPreset::P3
        );
        assert_eq!(
            select_preset(&uhd120, false, Some("")).unwrap(),
            EncoderPreset::P2
        );
        assert_eq!(
            select_preset(&uhd120, true, None).unwrap(),
            EncoderPreset::P4
        );
        assert_eq!(
            select_preset(&uhd120, true, Some("p5")).unwrap(),
            EncoderPreset::P5
        );
        assert!(select_preset(&uhd120, false, Some("p6")).is_err());
        assert!(select_preset(&uhd120, false, Some("fast")).is_err());
    }

    #[test]
    fn input_preference_parses_ab_values_and_rejects_unknown() {
        assert_eq!(
            parse_input_preference(None).unwrap(),
            InputPathPreference::Auto
        );
        assert_eq!(
            parse_input_preference(Some("")).unwrap(),
            InputPathPreference::Auto
        );
        assert_eq!(
            parse_input_preference(Some("auto")).unwrap(),
            InputPathPreference::Auto
        );
        assert_eq!(
            parse_input_preference(Some("cuda")).unwrap(),
            InputPathPreference::CudaSurface
        );
        assert_eq!(
            parse_input_preference(Some("CUDA_SURFACE")).unwrap(),
            InputPathPreference::CudaSurface
        );
        assert_eq!(
            parse_input_preference(Some("nvenc_buffer")).unwrap(),
            InputPathPreference::NvencBuffer
        );
        assert_eq!(
            parse_input_preference(Some("buffer")).unwrap(),
            InputPathPreference::NvencBuffer
        );
        assert_eq!(
            parse_input_preference(Some("host")).unwrap(),
            InputPathPreference::NvencBuffer
        );
        assert!(parse_input_preference(Some("d3d11")).is_err());
    }

    #[test]
    fn cuda_pitch_validation_enforces_256_byte_alignment_and_row_width() {
        // 4K P010: row_bytes == 7680 == 30 * 256 (exact 1D fast-path pitch).
        assert_eq!(
            validate_cuda_pitch(7680, 3840, InputFormat::P010Bt2020Pq).unwrap(),
            7680
        );
        assert_eq!(
            validate_cuda_pitch(8192, 3840, InputFormat::P010Bt2020Pq).unwrap(),
            7680
        );
        assert!(validate_cuda_pitch(7682, 3840, InputFormat::P010Bt2020Pq).is_err());
        assert!(validate_cuda_pitch(7424, 3840, InputFormat::P010Bt2020Pq).is_err());

        // 640px NV12: row_bytes == 640, needs >= 768 (multiple of 256).
        assert!(validate_cuda_pitch(640, 640, InputFormat::Nv12Bt709).is_err());
        assert_eq!(
            validate_cuda_pitch(768, 640, InputFormat::Nv12Bt709).unwrap(),
            640
        );
    }
}
