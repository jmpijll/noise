//! Windows Graphics Capture texture to a registered NVENC NV12 or P010 surface.
//! Only the marker row leaves the GPU in the capture probe.
use crate::window_capture::texture::tex2d;
use super::cuda::{self, Primary};
use crate::window_capture::SourcePixels;
use anyhow::{Context, Result, ensure};
use mini_cuda::{
    CUDA_MEMCPY2D_st, CUarray, CUdeviceptr, CUfunction, CUmemorytype, CUmodule, CUresult, CUstream,
};
use std::{ffi::c_void, ptr};
use windows::{
    Win32::{
        Graphics::{
            Direct3D11::*,
            Dxgi::Common::{
                DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
            },
        },
        System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
    },
    core::{Interface, PCSTR, w},
};

type Resource = *mut c_void;
type Register = unsafe extern "system" fn(*mut Resource, *mut c_void, u32) -> CUresult;
type Unregister = unsafe extern "system" fn(Resource) -> CUresult;
type Map = unsafe extern "system" fn(u32, *mut Resource, CUstream) -> CUresult;
type GetArray = unsafe extern "system" fn(*mut CUarray, Resource, u32, u32) -> CUresult;

struct Interop {
    register: Register,
    unregister: Unregister,
    map: Map,
    unmap: Map,
    array: GetArray,
}

impl Interop {
    fn load() -> Result<Self> {
        // mini-cuda holds the loaded driver for the lifetime of the process.
        let module = unsafe { GetModuleHandleW(w!("nvcuda.dll")) }?;
        macro_rules! driver_proc {
            ($name:literal, $ty:ty) => {{
                let proc = unsafe { GetProcAddress(module, PCSTR(concat!($name, "\0").as_ptr())) }
                    .context(concat!("CUDA driver missing ", $name))?;
                // Each type matches the Windows driver ABI for its named entry.
                unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(proc) }
            }};
        }
        Ok(Self {
            register: driver_proc!("cuGraphicsD3D11RegisterResource", Register),
            unregister: driver_proc!("cuGraphicsUnregisterResource", Unregister),
            map: driver_proc!("cuGraphicsMapResources", Map),
            unmap: driver_proc!("cuGraphicsUnmapResources", Map),
            array: driver_proc!("cuGraphicsSubResourceGetMappedArray", GetArray),
        })
    }
}

pub(crate) struct TextureBridge {
    primary: Primary,
    interop: Interop,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    shared: ID3D11Texture2D,
    resource: Resource,
    module: CUmodule,
    kernel: CUfunction,
    staging: CUdeviceptr,
    pixels: SourcePixels,
    row_bytes: usize,
    stride: usize,
    width: u32,
    height: u32,
}

impl TextureBridge {
    pub(crate) fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
        pixels: SourcePixels,
    ) -> Result<Self> {
        let (format, bytes_per_pixel, kernel) = match pixels {
            SourcePixels::Bgra8 => (DXGI_FORMAT_B8G8R8A8_UNORM, 4, c"captured_bgra_to_nv12"),
            SourcePixels::ScRgb16 => (DXGI_FORMAT_R16G16B16A16_FLOAT, 8, c"captured_scrgb_to_p010"),
        };
        let row_bytes = width as usize * bytes_per_pixel;
        let primary = Primary::retain()?;
        let interop = Interop::load()?;
        let desc = tex2d(width, height, format, D3D11_USAGE_DEFAULT, D3D11_BIND_SHADER_RESOURCE.0 as u32, 0);
        let mut texture = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }?;
        let mut bridge = Self {
            primary,
            interop,
            device: device.clone(),
            context: context.clone(),
            shared: texture.context("D3D11 returned no bridge texture")?,
            resource: ptr::null_mut(),
            module: ptr::null_mut(),
            kernel: ptr::null_mut(),
            staging: 0,
            pixels,
            row_bytes,
            stride: 0,
            width,
            height,
        };
        let _current = bridge.primary.enter()?;
        let api = bridge.primary.api;
        let resource: ID3D11Resource = bridge.shared.cast()?;
        // Register the owned interop texture once. A WGC frame pool can rotate
        // textures and retains exclusive ownership until each frame is closed.
        unsafe {
            let mut registered = ptr::null_mut();
            cuda::check(
                (bridge.interop.register)(&mut registered, resource.as_raw(), 0),
                "cuGraphicsD3D11RegisterResource (capture and NVENC need a common NVIDIA adapter)",
            )?;
            bridge.resource = registered;
            let mut buffer = 0;
            cuda::check(
                (api.cuMemAllocPitch)(
                    &mut buffer,
                    &mut bridge.stride,
                    row_bytes,
                    height as usize,
                    16,
                ),
                "cuMemAllocPitch(capture)",
            )?;
            bridge.staging = buffer;
            let ptx = concat!(include_str!("capture.ptx"), "\0");
            cuda::check(
                (api.cuModuleLoadData)(&mut bridge.module, ptx.as_ptr().cast()),
                "cuModuleLoadData(capture)",
            )?;
            cuda::check(
                (api.cuModuleGetFunction)(&mut bridge.kernel, bridge.module, kernel.as_ptr()),
                "cuModuleGetFunction(capture)",
            )?;
        }
        Ok(bridge)
    }

    /// # Safety
    /// Read the synchronized NV12 destination of the preceding conversion.
    pub(crate) unsafe fn sample(&self, dst: CUdeviceptr, pitch: usize, id: u32) -> Result<Vec<u8>> {
        ensure!(
            self.pixels == SourcePixels::Bgra8,
            "SDR quality sampling requires NV12"
        );
        unsafe { super::quality::read(self.primary.api, dst, pitch, (self.width, self.height), id) }
    }

    /// The caller owns a writable NV12 or P010 destination of at least pitch*(h+h/2)
    /// bytes, with the same CUDA primary context current during this call.
    pub(crate) unsafe fn convert(
        &mut self,
        texture: &ID3D11Texture2D,
        dst: CUdeviceptr,
        pitch: usize,
        stream: CUstream,
    ) -> Result<()> {
        let bytes_per_sample = if self.pixels == SourcePixels::ScRgb16 {
            2
        } else {
            1
        };
        ensure!(
            dst != 0
                && pitch >= self.width as usize * bytes_per_sample
                && pitch.is_multiple_of(bytes_per_sample),
            "invalid encoder destination"
        );
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        let expected = match self.pixels {
            SourcePixels::Bgra8 => DXGI_FORMAT_B8G8R8A8_UNORM,
            SourcePixels::ScRgb16 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        };
        ensure!(
            desc.Format == expected && desc.Width >= self.width && desc.Height >= self.height,
            "captured texture format or size changed"
        );
        ensure!(
            unsafe { texture.GetDevice()? } == self.device,
            "captured frame belongs to a different D3D device"
        );
        let area = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: self.width,
            bottom: self.height,
            back: 1,
        };
        // Mapping orders the pending D3D copy ahead of CUDA reads.
        unsafe {
            self.context
                .CopySubresourceRegion(&self.shared, 0, 0, 0, 0, texture, 0, Some(&area));
        }
        let mut resource = self.resource;
        cuda::check(
            unsafe { (self.interop.map)(1, &mut resource, stream) },
            "cuGraphicsMapResources",
        )
        .map_err(|err| attach_device_removed_reason(&self.device, err))?;
        let api = self.primary.api;
        let copied = (|| -> Result<()> {
            let mut array = ptr::null_mut();
            cuda::check(
                unsafe { (self.interop.array)(&mut array, resource, 0, 0) },
                "cuGraphicsSubResourceGetMappedArray",
            )?;
            let copy = CUDA_MEMCPY2D_st {
                srcXInBytes: 0,
                srcY: 0,
                srcMemoryType: CUmemorytype::CU_MEMORYTYPE_ARRAY,
                srcHost: ptr::null(),
                srcDevice: 0,
                srcArray: array,
                srcPitch: 0,
                dstXInBytes: 0,
                dstY: 0,
                dstMemoryType: CUmemorytype::CU_MEMORYTYPE_DEVICE,
                dstHost: ptr::null_mut(),
                dstDevice: self.staging,
                dstArray: ptr::null_mut(),
                dstPitch: self.stride,
                WidthInBytes: self.row_bytes,
                Height: self.height as usize,
            };
            cuda::check(
                unsafe { (api.cuMemcpy2DAsync_v2)(&copy, stream) },
                "cuMemcpy2DAsync(WGC array)",
            )
        })();
        let unmapped = cuda::check(
            unsafe { (self.interop.unmap)(1, &mut resource, stream) },
            "cuGraphicsUnmapResources",
        );
        copied.map_err(|err| attach_device_removed_reason(&self.device, err))?;
        unmapped.map_err(|err| attach_device_removed_reason(&self.device, err))?;
        let (mut src, mut stride, mut dst, mut pitch, mut w, mut h) = (
            self.staging,
            self.stride as u64,
            dst,
            pitch as u64,
            self.width,
            self.height,
        );
        let mut args: [*mut c_void; 6] = [
            ptr::from_mut(&mut src).cast(),
            ptr::from_mut(&mut stride).cast(),
            ptr::from_mut(&mut dst).cast(),
            ptr::from_mut(&mut pitch).cast(),
            ptr::from_mut(&mut w).cast(),
            ptr::from_mut(&mut h).cast(),
        ];
        cuda::check(
            unsafe {
                (api.cuLaunchKernel)(
                    self.kernel,
                    w.div_ceil(32),
                    h.div_ceil(16),
                    1,
                    16,
                    8,
                    1,
                    0,
                    stream,
                    args.as_mut_ptr(),
                    ptr::null_mut(),
                )
            },
            "cuLaunchKernel(capture colour conversion)",
        )
        .map_err(|err| attach_device_removed_reason(&self.device, err))?;
        cuda::check(
            unsafe { (api.cuStreamSynchronize)(stream) },
            "cuStreamSynchronize(capture colour conversion)",
        )
        .map_err(|err| attach_device_removed_reason(&self.device, err))
    }
}

fn attach_device_removed_reason(device: &ID3D11Device, err: anyhow::Error) -> anyhow::Error {
    // SAFETY: read-only D3D11 device health query on a live device reference.
    match unsafe { device.GetDeviceRemovedReason() } {
        Ok(()) => err,
        Err(reason) => err.context(format!(
            "D3D11 capture device removed (GetDeviceRemovedReason=0x{:08x})",
            reason.code().0 as u32
        )),
    }
}

impl Drop for TextureBridge {
    fn drop(&mut self) {
        let Ok(_current) = self.primary.enter() else {
            return;
        };
        let api = self.primary.api;
        unsafe {
            (api.cuCtxSynchronize)();
            if !self.resource.is_null() {
                (self.interop.unregister)(self.resource);
            }
            if self.staging != 0 {
                (api.cuMemFree_v2)(self.staging);
            }
            if !self.module.is_null() {
                (api.cuModuleUnload)(self.module);
            }
        }
    }
}
