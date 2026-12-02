//! Win32, D3D11/DXGI, and CUDA-D3D11 interop backend for the dual-track
//! side-by-side SDR presentation sink.
//!
//! Device creation can start before Watch. Its immediate context, swap chain
//! and interop resources are used only on the presentation thread.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use mini_cuda::{CUDA_MEMCPY2D_st, CUarray, CUdeviceptr, CUmemorytype, CUresult, CUstream};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HANDLE, HINSTANCE, HMODULE, HWND,
    LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_11_1, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_BUFFER_DESC,
    D3D11_COMPARISON_NEVER, D3D11_CPU_ACCESS_READ, D3D11_CPU_ACCESS_WRITE,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_MAP_READ,
    D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE, D3D11_SAMPLER_DESC, D3D11_SDK_VERSION,
    D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
    D3D11_USAGE_STAGING, D3D11_VIEWPORT, D3D11CreateDevice, ID3D11Buffer, ID3D11Device,
    ID3D11DeviceContext, ID3D11PixelShader, ID3D11RenderTargetView, ID3D11Resource,
    ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND, DwmFlush, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_INVALID_CALL, DXGI_ERROR_NOT_FOUND,
    DXGI_FEATURE_PRESENT_ALLOW_TEARING, DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT,
    DXGI_PRESENT_ALLOW_TEARING, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter, IDXGIAdapter1, IDXGIDevice1, IDXGIFactory2,
    IDXGIFactory5, IDXGIOutput6, IDXGISwapChain1, IDXGISwapChain3,
};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_FLAGS, EnumDisplaySettingsExW,
    GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFOEXW, MonitorFromWindow,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CREATE_WAITABLE_TIMER_MANUAL_RESET, SetWaitableTimer,
    TIMER_ALL_ACCESS,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, HWND_BOTTOM,
    MA_NOACTIVATE, MINMAXINFO, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
    PeekMessageW, PostMessageW, QS_ALLINPUT, RegisterClassExW, SWP_NOACTIVATE, SWP_SHOWWINDOW,
    SetWindowPos, TranslateMessage, WM_APP, WM_CLOSE, WM_DPICHANGED, WM_ERASEBKGND,
    WM_GETMINMAXINFO, WM_MOUSEACTIVATE, WNDCLASS_STYLES, WNDCLASSEXW, WS_CLIPCHILDREN,
    WS_CLIPSIBLINGS, WS_EX_NOACTIVATE, WS_EX_NOPARENTNOTIFY, WS_POPUP,
};
use windows::core::{BOOL, HRESULT, Interface, PCSTR, PCWSTR, s, w};

use super::super::super::cuda::{self, Primary};
use super::{
    INVALID_MARKER_WORD, MARKER_CELLS, PresentationColor, marker_bounds, marker_sample_x,
    marker_sample_y,
};

pub(super) const WINDOW_CLASS_NAME: &str = "NoiseRelayDecodedPresentationWindow";
pub(super) const WM_APP_WAKE: u32 = WM_APP + 2;

const MAX_TRACK_OVERRIDE: i32 = 32_768;
const SWAP_CHAIN_BUFFERS: u32 = 3;
const SHADER_SOURCE: &str = include_str!("present.hlsl");

static CLASS_REGISTERED: Mutex<bool> = Mutex::new(false);

type CuGraphicsResource = *mut c_void;
type CuRegisterD3D11 =
    unsafe extern "system" fn(*mut CuGraphicsResource, *mut c_void, u32) -> CUresult;
type CuUnregister = unsafe extern "system" fn(CuGraphicsResource) -> CUresult;
type CuMapResources = unsafe extern "system" fn(u32, *mut CuGraphicsResource, CUstream) -> CUresult;
type CuGetMappedArray =
    unsafe extern "system" fn(*mut CUarray, CuGraphicsResource, u32, u32) -> CUresult;

pub(super) struct CudaD3D11Interop {
    register: CuRegisterD3D11,
    unregister: CuUnregister,
    map: CuMapResources,
    unmap: CuMapResources,
    array: CuGetMappedArray,
}

impl CudaD3D11Interop {
    pub(super) fn load() -> Result<Self> {
        // SAFETY: `mini-cuda` already loaded `nvcuda.dll` via `Primary::retain`.
        let module = unsafe { GetModuleHandleW(w!("nvcuda.dll")) }
            .context("GetModuleHandleW(nvcuda.dll)")?;
        macro_rules! driver_proc {
            ($name:literal, $ty:ty) => {{
                let proc = unsafe { GetProcAddress(module, PCSTR(concat!($name, "\0").as_ptr())) }
                    .context(concat!("CUDA driver missing ", $name))?;
                // SAFETY: matches the Windows x64 CUDA driver ABI for the named symbol.
                unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(proc) }
            }};
        }
        Ok(Self {
            register: driver_proc!("cuGraphicsD3D11RegisterResource", CuRegisterD3D11),
            unregister: driver_proc!("cuGraphicsUnregisterResource", CuUnregister),
            map: driver_proc!("cuGraphicsMapResources", CuMapResources),
            unmap: driver_proc!("cuGraphicsUnmapResources", CuMapResources),
            array: driver_proc!("cuGraphicsSubResourceGetMappedArray", CuGetMappedArray),
        })
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PresentParams {
    tile_width: u32,
    tile_height: u32,
    left_ready: u32,
    right_ready: u32,
    marker_width: u32,
    marker_height: u32,
    idle_marker_word: u32,
    color_mode: u32,
    image_rect: [[u32; 4]; 2],
}

// Backbuffer coordinates for a source with square pixels. Both the decoder and
// the swap chain may have different aspect ratios (for example a portrait share).
fn image_rect(tile: (u32, u32), coded: (u32, u32)) -> [u32; 4] {
    if tile.0 == 0 || tile.1 == 0 {
        return [0; 4];
    }
    let (tw, th) = tile;
    let (cw, ch) = coded;
    let (w, h) = if u64::from(cw) * u64::from(th) > u64::from(tw) * u64::from(ch) {
        (
            tw,
            ((u64::from(tw) * u64::from(ch) / u64::from(cw)) as u32).max(1),
        )
    } else {
        (
            ((u64::from(th) * u64::from(cw) / u64::from(ch)) as u32).max(1),
            th,
        )
    };
    [(tw - w) / 2, (th - h) / 2, w, h]
}

// The shader lays out backbuffer pixels; DXGI then stretches them into the
// client area. Fit in display pixels first to letterbox each source exactly once.
fn playback_rect(buffer: (u32, u32), display: (u32, u32), coded: (u32, u32)) -> [u32; 4] {
    if display.0 == 0 || display.1 == 0 {
        return [0; 4];
    }
    let [_, _, w, h] = image_rect(display, coded);
    let scale = |len: u32, from: u32, to: u32| {
        ((u64::from(len) * u64::from(to) + u64::from(from) / 2) / u64::from(from)) as u32
    };
    let w = scale(w, display.0, buffer.0).clamp(1, buffer.0);
    let h = scale(h, display.1, buffer.1).clamp(1, buffer.1);
    [(buffer.0 - w) / 2, (buffer.1 - h) / 2, w, h]
}

struct SlotTextures {
    color: PresentationColor,
    coded: (u32, u32),
    _y_tex: ID3D11Texture2D,
    _uv_tex: ID3D11Texture2D,
    y_srv: ID3D11ShaderResourceView,
    uv_srv: ID3D11ShaderResourceView,
    y_cuda: CuGraphicsResource,
    uv_cuda: CuGraphicsResource,
}

impl SlotTextures {
    fn create(
        device: &ID3D11Device,
        interop: &CudaD3D11Interop,
        primary: &Primary,
        coded: (u32, u32),
        color: PresentationColor,
    ) -> Result<Self> {
        let (w, h) = coded;
        let y_desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: if color == PresentationColor::Sdr709 {
                DXGI_FORMAT_R8_UNORM
            } else {
                DXGI_FORMAT_R16_UNORM
            },
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let uv_desc = D3D11_TEXTURE2D_DESC {
            Width: w / 2,
            Height: h / 2,
            MipLevels: 1,
            ArraySize: 1,
            Format: if color == PresentationColor::Sdr709 {
                DXGI_FORMAT_R8G8_UNORM
            } else {
                DXGI_FORMAT_R16G16_UNORM
            },
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };

        let mut y_tex = None;
        let mut uv_tex = None;
        // SAFETY: valid D3D11 device and 2D texture descriptors.
        unsafe {
            device
                .CreateTexture2D(&y_desc, None, Some(&mut y_tex))
                .context("CreateTexture2D(R8_UNORM Y)")?;
            device
                .CreateTexture2D(&uv_desc, None, Some(&mut uv_tex))
                .context("CreateTexture2D(R8G8_UNORM UV)")?;
        }
        let y_tex = y_tex.ok_or_else(|| anyhow!("CreateTexture2D returned no Y texture"))?;
        let uv_tex = uv_tex.ok_or_else(|| anyhow!("CreateTexture2D returned no UV texture"))?;

        let mut y_srv = None;
        let mut uv_srv = None;
        // SAFETY: valid default SRV creation for single-mip non-MSAA 2D textures.
        unsafe {
            device
                .CreateShaderResourceView(&y_tex, None, Some(&mut y_srv))
                .context("CreateShaderResourceView(Y)")?;
            device
                .CreateShaderResourceView(&uv_tex, None, Some(&mut uv_srv))
                .context("CreateShaderResourceView(UV)")?;
        }
        let y_srv = y_srv.ok_or_else(|| anyhow!("CreateShaderResourceView returned no Y SRV"))?;
        let uv_srv =
            uv_srv.ok_or_else(|| anyhow!("CreateShaderResourceView returned no UV SRV"))?;

        let y_res: ID3D11Resource = y_tex.cast()?;
        let uv_res: ID3D11Resource = uv_tex.cast()?;

        let _current = primary.enter()?;
        let mut y_cuda = ptr::null_mut();
        let mut uv_cuda = ptr::null_mut();
        // SAFETY: CUDA primary context is current; D3D11 device matches the CUDA NVIDIA adapter.
        unsafe {
            cuda::check(
                (interop.register)(&mut y_cuda, y_res.as_raw(), 0),
                "cuGraphicsD3D11RegisterResource(Y)",
            )?;
            if let Err(err) = cuda::check(
                (interop.register)(&mut uv_cuda, uv_res.as_raw(), 0),
                "cuGraphicsD3D11RegisterResource(UV)",
            ) {
                let _ = (interop.unregister)(y_cuda);
                return Err(err);
            }
        }

        Ok(Self {
            color,
            coded,
            _y_tex: y_tex,
            _uv_tex: uv_tex,
            y_srv,
            uv_srv,
            y_cuda,
            uv_cuda,
        })
    }

    fn upload_nv12(
        &mut self,
        interop: &CudaD3D11Interop,
        primary: &Primary,
        stream: CUstream,
        src_ptr: CUdeviceptr,
        src_pitch: usize,
    ) -> Result<()> {
        let (w, h) = self.coded;
        let _current = primary.enter()?;
        let mut resources = [self.y_cuda, self.uv_cuda];
        // SAFETY: primary CUDA context is current; D3D11 SRVs were unbound before mapping.
        cuda::check(
            unsafe { (interop.map)(2, resources.as_mut_ptr(), stream) },
            "cuGraphicsMapResources(NV12 planes)",
        )?;

        let copy_res = (|| -> Result<()> {
            let mut y_array: CUarray = ptr::null_mut();
            let mut uv_array: CUarray = ptr::null_mut();
            // SAFETY: both resources are mapped.
            unsafe {
                cuda::check(
                    (interop.array)(&mut y_array, resources[0], 0, 0),
                    "cuGraphicsSubResourceGetMappedArray(Y)",
                )?;
                cuda::check(
                    (interop.array)(&mut uv_array, resources[1], 0, 0),
                    "cuGraphicsSubResourceGetMappedArray(UV)",
                )?;
                let copy_y = CUDA_MEMCPY2D_st {
                    srcXInBytes: 0,
                    srcY: 0,
                    srcMemoryType: CUmemorytype::CU_MEMORYTYPE_DEVICE,
                    srcHost: ptr::null(),
                    srcDevice: src_ptr,
                    srcArray: ptr::null_mut(),
                    srcPitch: src_pitch,
                    dstXInBytes: 0,
                    dstY: 0,
                    dstMemoryType: CUmemorytype::CU_MEMORYTYPE_ARRAY,
                    dstHost: ptr::null_mut(),
                    dstDevice: 0,
                    dstArray: y_array,
                    dstPitch: 0,
                    WidthInBytes: w as usize * self.color.bytes_per_sample(),
                    Height: h as usize,
                };
                cuda::check(
                    (primary.api.cuMemcpy2DAsync_v2)(&copy_y, stream),
                    "cuMemcpy2DAsync_v2(Y)",
                )?;
                let copy_uv = CUDA_MEMCPY2D_st {
                    srcXInBytes: 0,
                    srcY: 0,
                    srcMemoryType: CUmemorytype::CU_MEMORYTYPE_DEVICE,
                    srcHost: ptr::null(),
                    srcDevice: src_ptr + (src_pitch * h as usize) as u64,
                    srcArray: ptr::null_mut(),
                    srcPitch: src_pitch,
                    dstXInBytes: 0,
                    dstY: 0,
                    dstMemoryType: CUmemorytype::CU_MEMORYTYPE_ARRAY,
                    dstHost: ptr::null_mut(),
                    dstDevice: 0,
                    dstArray: uv_array,
                    dstPitch: 0,
                    WidthInBytes: w as usize * self.color.bytes_per_sample(),
                    Height: (h / 2) as usize,
                };
                cuda::check(
                    (primary.api.cuMemcpy2DAsync_v2)(&copy_uv, stream),
                    "cuMemcpy2DAsync_v2(UV)",
                )?;
                cuda::check(
                    (primary.api.cuStreamSynchronize)(stream),
                    "cuStreamSynchronize(interop upload)",
                )
            }
        })();

        // Always unmap before returning, even if copy/sync failed, so resources never stay mapped.
        // SAFETY: matches the successful `cuGraphicsMapResources` above.
        let unmap_res = cuda::check(
            unsafe { (interop.unmap)(2, resources.as_mut_ptr(), stream) },
            "cuGraphicsUnmapResources(NV12 planes)",
        );
        copy_res?;
        unmap_res?;
        Ok(())
    }

    /// Unregister CUDA graphics resources BEFORE dropping the underlying D3D11 textures/device.
    fn unregister(&mut self, interop: &CudaD3D11Interop, primary: &Primary) {
        let Ok(_current) = primary.enter() else {
            return;
        };
        // SAFETY: CUDA primary context is current; D3D11 textures are still alive.
        unsafe {
            let _ = (primary.api.cuCtxSynchronize)();
            if !self.y_cuda.is_null() {
                let _ = (interop.unregister)(self.y_cuda);
                self.y_cuda = ptr::null_mut();
            }
            if !self.uv_cuda.is_null() {
                let _ = (interop.unregister)(self.uv_cuda);
                self.uv_cuda = ptr::null_mut();
            }
        }
    }
}

pub(super) struct WindowGuard {
    pub(super) hwnd: HWND,
}

impl Drop for WindowGuard {
    fn drop(&mut self) {
        if !self.hwnd.is_invalid() {
            // SAFETY: destroyed on the exact GUI thread that created it.
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            pump_messages();
        }
    }
}

pub(super) struct PresenterMetadata {
    pub(super) adapter_name: String,
    pub(super) adapter_luid: i64,
    pub(super) matched_cuda_adapter: bool,
    pub(super) display_name: Option<String>,
    pub(super) display_refresh_hz: Option<u32>,
    pub(super) allow_tearing_supported: bool,
}

struct BackBuffer {
    view: ID3D11RenderTargetView,
    texture: ID3D11Texture2D,
}

impl BackBuffer {
    fn new(device: &ID3D11Device, swap_chain: &IDXGISwapChain1) -> Result<Self> {
        // SAFETY: buffer 0 exists on a flip-model swap chain.
        let texture: ID3D11Texture2D =
            unsafe { swap_chain.GetBuffer(0) }.context("IDXGISwapChain1::GetBuffer(0)")?;
        let mut view = None;
        // SAFETY: valid backbuffer texture.
        unsafe { device.CreateRenderTargetView(&texture, None, Some(&mut view)) }
            .context("CreateRenderTargetView")?;
        let view = view.ok_or_else(|| anyhow!("CreateRenderTargetView returned no RTV"))?;
        Ok(Self { view, texture })
    }
}

pub(super) struct PresenterD3D {
    color: PresentationColor,
    tile_colors: [PresentationColor; 2],
    pq_target: Option<(HWND, windows::Win32::Graphics::Gdi::HMONITOR)>,
    primary: Primary,
    interop: CudaD3D11Interop,
    cuda_stream: CUstream,
    _factory: IDXGIFactory2,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain1,
    back_buffer: Option<BackBuffer>,
    staging_row: Option<ID3D11Texture2D>,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cbuffer: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    viewport: D3D11_VIEWPORT,
    tiles: u32,
    tile_size: (u32, u32),
    window_size: (u32, u32),
    marker_width: u32,
    marker_height: u32,
    marker_y: u32,
    slots: [Option<SlotTextures>; 2],
    vsync: bool,
    allow_tearing_supported: bool,
    use_tearing_present: bool,
    adapter_name: String,
    adapter_luid: i64,
    matched_cuda_adapter: bool,
    display_name: Option<String>,
    display_refresh_hz: Option<u32>,
}

pub(super) struct GraphicsDevice {
    factory: IDXGIFactory2,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    matched_cuda_adapter: bool,
    select_adapter_us: u64,
    create_device_us: u64,
}

impl GraphicsDevice {
    pub(super) fn create() -> Result<Self> {
        let start = Instant::now();
        let cuda_luid = query_cuda_device_luid()?;
        // SAFETY: creates DXGI 1.2 factory.
        let factory: IDXGIFactory2 =
            unsafe { CreateDXGIFactory1() }.context("CreateDXGIFactory1")?;
        let (adapter, matched_cuda_adapter) = select_adapter_by_luid(&factory, cuda_luid);

        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut device = None;
        let mut context = None;
        let driver_type = if adapter.is_some() {
            D3D_DRIVER_TYPE_UNKNOWN
        } else {
            D3D_DRIVER_TYPE_HARDWARE
        };
        let base_adapter = adapter
            .as_ref()
            .map(|a| a.cast::<IDXGIAdapter>())
            .transpose()?;

        let select_adapter_us = start.elapsed().as_micros() as u64;
        let start = Instant::now();
        // SAFETY: standard D3D11 device creation on the CUDA-matched NVIDIA adapter.
        unsafe {
            D3D11CreateDevice(
                base_adapter.as_ref(),
                driver_type,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .context("D3D11CreateDevice(presentation)")?;

        let device = device.ok_or_else(|| anyhow!("D3D11CreateDevice returned no device"))?;
        let context = context.ok_or_else(|| anyhow!("D3D11CreateDevice returned no context"))?;

        Ok(Self {
            factory,
            device,
            context,
            matched_cuda_adapter,
            select_adapter_us,
            create_device_us: start.elapsed().as_micros() as u64,
        })
    }
}

pub(super) struct RenderedSamples {
    pub(super) markers: [[u8; MARKER_CELLS]; 2],
    pub(super) patches: Option<[[[u16; 3]; 6]; 2]>,
}

impl PresenterD3D {
    pub(super) fn new(
        hwnd: HWND,
        config: super::PresentationConfig,
        window_size: (u32, u32),
        window: super::PresentationWindow,
        tile_colors: [PresentationColor; 2],
        device: super::PresentationDevice,
        startup: &mut super::PresentationStartup,
    ) -> Result<Self> {
        let super::PresentationConfig { vsync, color, .. } = config;
        let tiles = window.tiles();
        let tile_size = (window_size.0 / tiles, window_size.1);
        // Shader bytecode is independent of the adapter and can be compiled
        // on this thread while D3D11CreateDevice is still running.
        let start = Instant::now();
        let vs_blob = compile_shader("vs_main", s!("vs_main"), s!("vs_5_0"))?;
        let ps_blob = compile_shader("ps_main", s!("ps_main"), s!("ps_5_0"))?;
        startup.compile_shaders_us = start.elapsed().as_micros() as u64;
        let GraphicsDevice {
            factory,
            device,
            context,
            matched_cuda_adapter,
            select_adapter_us,
            create_device_us,
        } = device.take()?;
        startup.select_adapter_us = select_adapter_us;
        startup.create_d3d_device_us = create_device_us;
        let start = Instant::now();
        let primary = Primary::retain()?;
        let interop = CudaD3D11Interop::load()?;
        let dxgi_device: IDXGIDevice1 = device.cast().context("ID3D11Device -> IDXGIDevice1")?;
        // SAFETY: valid IDXGIDevice1.
        let _ = unsafe { dxgi_device.SetMaximumFrameLatency(1) };

        // SAFETY: query actual adapter description bound to the D3D11 device.
        let adapter_desc = unsafe {
            let a = dxgi_device
                .GetAdapter()
                .context("IDXGIDevice::GetAdapter")?;
            let a1: IDXGIAdapter1 = a.cast()?;
            a1.GetDesc1().context("IDXGIAdapter1::GetDesc1")?
        };
        let adapter_name = utf16_z_to_string(&adapter_desc.Description);
        let adapter_luid = ((adapter_desc.AdapterLuid.HighPart as i64) << 32)
            | (adapter_desc.AdapterLuid.LowPart as i64);

        // Prevent Alt+Enter from ever altering host display settings.
        // SAFETY: valid DXGI factory and HWND.
        unsafe { factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER) }
            .context("MakeWindowAssociation(DXGI_MWA_NO_ALT_ENTER)")?;

        let allow_tearing_supported = check_allow_tearing(&factory);
        let format = if color == PresentationColor::Pq2020 {
            DXGI_FORMAT_R10G10B10A2_UNORM
        } else {
            DXGI_FORMAT_B8G8R8A8_UNORM
        };
        if color == PresentationColor::Pq2020 && window.panel().is_none() {
            move_to_active_hdr_output(&dxgi_device, hwnd)?;
        }
        let (swap_chain, use_tearing_present) = create_swap_chain(
            &factory,
            &device,
            hwnd,
            window_size.0,
            window_size.1,
            allow_tearing_supported && !vsync,
            format,
        )?;
        if color != PresentationColor::Sdr709 {
            let chain: IDXGISwapChain3 = swap_chain.cast()?;
            let space = if color == PresentationColor::Pq2020 {
                let output: IDXGIOutput6 = unsafe { chain.GetContainingOutput()? }.cast()?;
                let description = unsafe { output.GetDesc1()? };
                ensure!(
                    description.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
                        && description.BitsPerColor >= 10,
                    "presentation window is outside an active 10-bit PQ output"
                );
                DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
            } else {
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
            };
            ensure!(
                unsafe { chain.CheckColorSpaceSupport(space)? }
                    & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32
                    != 0,
                "DXGI cannot present the requested colour space"
            );
            unsafe { chain.SetColorSpace1(space)? };
        }

        let back_buffer = BackBuffer::new(&device, &swap_chain)?;

        // Single-row staging texture spanning BOTH tiles for post-render backbuffer marker readback.
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: window_size.0,
            Height: if color == PresentationColor::Sdr709 {
                1
            } else {
                2
            },
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging_row = None;
        if matches!(window, super::PresentationWindow::Fixture) {
            // SAFETY: valid CPU-readable staging texture descriptor.
            unsafe { device.CreateTexture2D(&staging_desc, None, Some(&mut staging_row)) }
                .context("CreateTexture2D(marker staging row)")?;
            ensure!(
                staging_row.is_some(),
                "CreateTexture2D returned no staging row"
            );
        }

        startup.configure_swap_chain_us = start.elapsed().as_micros() as u64;
        let start = Instant::now();

        let mut vs = None;
        let mut ps = None;
        // SAFETY: valid compiled DXBC bytecode.
        unsafe {
            device
                .CreateVertexShader(blob_bytes(&vs_blob), None, Some(&mut vs))
                .context("CreateVertexShader")?;
            device
                .CreatePixelShader(blob_bytes(&ps_blob), None, Some(&mut ps))
                .context("CreatePixelShader")?;
        }
        let vs = vs.ok_or_else(|| anyhow!("CreateVertexShader returned no shader"))?;
        let ps = ps.ok_or_else(|| anyhow!("CreatePixelShader returned no shader"))?;

        let cbuffer_desc = D3D11_BUFFER_DESC {
            ByteWidth: size_of::<PresentParams>() as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut cbuffer = None;
        // SAFETY: valid 32-byte 16-byte-aligned constant buffer descriptor.
        unsafe { device.CreateBuffer(&cbuffer_desc, None, Some(&mut cbuffer)) }
            .context("CreateBuffer(PresentParams)")?;
        let cbuffer = cbuffer.ok_or_else(|| anyhow!("CreateBuffer returned no constant buffer"))?;

        let sampler_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MipLODBias: 0.0,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            BorderColor: [0.0; 4],
            MinLOD: 0.0,
            MaxLOD: f32::MAX,
        };
        let mut sampler = None;
        // SAFETY: valid sampler state descriptor.
        unsafe { device.CreateSamplerState(&sampler_desc, Some(&mut sampler)) }
            .context("CreateSamplerState")?;
        let sampler = sampler.ok_or_else(|| anyhow!("CreateSamplerState returned no sampler"))?;

        let cuda_stream = {
            let _current = primary.enter()?;
            let mut stream = ptr::null_mut();
            // SAFETY: CUDA primary context is current; flag 1 = CU_STREAM_NON_BLOCKING.
            unsafe {
                cuda::check(
                    (primary.api.cuStreamCreate)(&mut stream, 1),
                    "cuStreamCreate(presentation)",
                )?;
            }
            stream
        };

        let (display_name, display_refresh_hz) = query_display_info(hwnd);
        let (marker_width, marker_height) = marker_bounds(tile_size.0, tile_size.1);
        let marker_y = marker_sample_y(tile_size.1);
        let viewport = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: window_size.0 as f32,
            Height: window_size.1 as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };

        startup.create_pipeline_us = start.elapsed().as_micros() as u64;
        Ok(Self {
            color,
            tile_colors,
            pq_target: (color == PresentationColor::Pq2020).then(|| {
                (hwnd, unsafe {
                    MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY)
                })
            }),
            primary,
            interop,
            cuda_stream,
            _factory: factory,
            device,
            context,
            swap_chain,
            back_buffer: Some(back_buffer),
            staging_row,
            vs,
            ps,
            cbuffer,
            sampler,
            viewport,
            tiles,
            tile_size,
            window_size,
            marker_width,
            marker_height,
            marker_y,
            slots: [None, None],
            vsync,
            allow_tearing_supported,
            use_tearing_present,
            adapter_name,
            adapter_luid,
            matched_cuda_adapter,
            display_name,
            display_refresh_hz,
        })
    }

    pub(super) fn resize_embedded(&mut self, size: (u32, u32)) -> Result<()> {
        if size == self.window_size {
            return Ok(());
        }
        let desc = unsafe { self.swap_chain.GetDesc1()? };
        // DXGI requires both the texture and all views to be released, including
        // the immediate context's reference to a bound render target.
        unsafe { self.context.OMSetRenderTargets(None, None) };
        drop(self.back_buffer.take());
        unsafe {
            self.context.Flush();
            self.swap_chain.ResizeBuffers(
                0,
                size.0,
                size.1,
                DXGI_FORMAT_UNKNOWN,
                DXGI_SWAP_CHAIN_FLAG(desc.Flags as i32),
            )
        }
        .context("ResizeBuffers(embedded playback)")?;
        if self.color != PresentationColor::Sdr709 {
            let chain: IDXGISwapChain3 = self.swap_chain.cast()?;
            let space = if self.color == PresentationColor::Pq2020 {
                DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
            } else {
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
            };
            unsafe { chain.SetColorSpace1(space) }.context("SetColorSpace1 after resize")?;
        }
        self.back_buffer = Some(BackBuffer::new(&self.device, &self.swap_chain)?);
        self.window_size = size;
        self.tile_size = (size.0 / self.tiles, size.1);
        self.viewport.Width = size.0 as f32;
        self.viewport.Height = size.1 as f32;
        Ok(())
    }

    pub(super) fn metadata(&self) -> PresenterMetadata {
        PresenterMetadata {
            adapter_name: self.adapter_name.clone(),
            adapter_luid: self.adapter_luid,
            matched_cuda_adapter: self.matched_cuda_adapter,
            display_name: self.display_name.clone(),
            display_refresh_hz: self.display_refresh_hz,
            allow_tearing_supported: self.allow_tearing_supported,
        }
    }

    pub(super) fn upload_slot(
        &mut self,
        slot_idx: usize,
        coded: (u32, u32),
        src_ptr: CUdeviceptr,
        src_pitch: usize,
    ) -> Result<()> {
        // Unbind SRVs before CUDA maps the underlying D3D11 textures for writing.
        // SAFETY: called on the D3D11 owning thread.
        unsafe {
            self.context
                .PSSetShaderResources(0, Some(&[None, None, None, None]));
        }

        let need_create = match self.slots[slot_idx].as_ref() {
            Some(tex) => tex.coded != coded,
            None => true,
        };
        if need_create {
            if let Some(mut old) = self.slots[slot_idx].take() {
                old.unregister(&self.interop, &self.primary);
            }
            let created = SlotTextures::create(
                &self.device,
                &self.interop,
                &self.primary,
                coded,
                self.tile_colors[slot_idx],
            )?;
            self.slots[slot_idx] = Some(created);
        }

        let tex = self.slots[slot_idx]
            .as_mut()
            .expect("slot textures initialized above");
        tex.upload_nv12(
            &self.interop,
            &self.primary,
            self.cuda_stream,
            src_ptr,
            src_pitch,
        )
    }

    /// Render both side-by-side tiles into the final DXGI swap-chain backbuffer,
    /// then read back the single marker row across both tiles from that backbuffer
    /// so reported pixel identity and completion timing are strictly honest.
    pub(super) fn render_and_read_backbuffer_markers(&self) -> Result<RenderedSamples> {
        self.draw_tiles([true; 2], true, None)?;
        self.read_backbuffer()
    }

    pub(super) fn draw_tiles(
        &self,
        visible: [bool; 2],
        markers: bool,
        panel: Option<(i32, i32)>,
    ) -> Result<()> {
        let back_buffer = self
            .back_buffer
            .as_ref()
            .context("missing DXGI backbuffer")?;
        if let Some((hwnd, monitor)) = self.pq_target {
            ensure!(
                unsafe {
                    self._factory.IsCurrent().as_bool()
                        && MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY) == monitor
                },
                "HDR output configuration changed; reopen the presenter to select an active PQ display"
            );
        }
        let [left, right] = self.tile_colors.map(|input| {
            if input == PresentationColor::Sdr709 && self.color == PresentationColor::Pq2020 {
                3 // SDR BT.709 to HDR10/PQ on a mixed viewer.
            } else {
                input as u32
            }
        });
        let params = PresentParams {
            tile_width: self.tile_size.0,
            tile_height: self.tile_size.1,
            left_ready: u32::from(visible[0] && self.slots[0].is_some()),
            right_ready: u32::from(visible[1] && self.slots[1].is_some()),
            marker_width: if markers { self.marker_width } else { 0 },
            marker_height: self.marker_height,
            idle_marker_word: INVALID_MARKER_WORD,
            color_mode: left | (right << 4),
            image_rect: std::array::from_fn(|index| {
                let mut tile = self.tile_size;
                if index == 1 && self.tiles == 2 {
                    tile.0 = self.window_size.0 - self.tile_size.0;
                }
                let coded = self.slots[index]
                    .as_ref()
                    .filter(|_| !markers)
                    .map_or(tile, |image| image.coded);
                match panel {
                    Some((w, h)) => {
                        let width = w.max(0) as u32;
                        let left = width / self.tiles;
                        let display = (
                            if index == 1 && self.tiles == 2 {
                                width - left
                            } else {
                                left
                            },
                            h.max(0) as u32,
                        );
                        playback_rect(tile, display, coded)
                    }
                    None => image_rect(tile, coded),
                }
            }),
        };

        let srvs: [Option<ID3D11ShaderResourceView>; 4] = [
            self.slots[0].as_ref().map(|s| s.y_srv.clone()),
            self.slots[0].as_ref().map(|s| s.uv_srv.clone()),
            self.slots[1].as_ref().map(|s| s.y_srv.clone()),
            self.slots[1].as_ref().map(|s| s.uv_srv.clone()),
        ];

        let mut mapped_cb = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: all D3D11 objects belong to this thread's device/context.
        unsafe {
            self.context
                .Map(
                    &self.cbuffer,
                    0,
                    D3D11_MAP_WRITE_DISCARD,
                    0,
                    Some(&mut mapped_cb),
                )
                .context("Map(PresentParams)")?;
            ptr::copy_nonoverlapping(
                (&params as *const PresentParams).cast::<u8>(),
                mapped_cb.pData.cast::<u8>(),
                size_of::<PresentParams>(),
            );
            self.context.Unmap(&self.cbuffer, 0);

            self.context
                .OMSetRenderTargets(Some(&[Some(back_buffer.view.clone())]), None);
            self.context.RSSetViewports(Some(&[self.viewport]));
            self.context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.context.VSSetShader(&self.vs, None);
            self.context.PSSetShader(&self.ps, None);
            self.context
                .PSSetConstantBuffers(0, Some(&[Some(self.cbuffer.clone())]));
            self.context.PSSetShaderResources(0, Some(&srvs));
            self.context
                .PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            self.context.Draw(3, 0);

            // Unbind RTV/SRVs before copying from back_buffer and before next CUDA interop map.
            self.context
                .PSSetShaderResources(0, Some(&[None, None, None, None]));
            self.context.OMSetRenderTargets(Some(&[None]), None);
        }

        Ok(())
    }

    fn read_backbuffer(&self) -> Result<RenderedSamples> {
        let back_buffer = self
            .back_buffer
            .as_ref()
            .context("missing DXGI backbuffer")?;
        let staging_row = self
            .staging_row
            .as_ref()
            .context("missing marker staging row")?;
        // Read back the single marker row from the actual rendered swap-chain backbuffer.
        let region = D3D11_BOX {
            left: 0,
            top: self.marker_y,
            front: 0,
            right: self.window_size.0,
            bottom: self.marker_y + 1,
            back: 1,
        };
        let mut mapped_row = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `back_buffer` and `staging_row` are BGRA8 textures on the same device;
        // `region` is within `window_size`.
        unsafe {
            self.context.CopySubresourceRegion(
                staging_row,
                0,
                0,
                0,
                0,
                &back_buffer.texture,
                0,
                Some(&region),
            );
            if self.color != PresentationColor::Sdr709 {
                let y = self.tile_size.1 * 40 / 360;
                let patch_row = D3D11_BOX {
                    top: y,
                    bottom: y + 1,
                    ..region
                };
                self.context.CopySubresourceRegion(
                    staging_row,
                    0,
                    0,
                    1,
                    0,
                    &back_buffer.texture,
                    0,
                    Some(&patch_row),
                );
            }
            self.context
                .Map(staging_row, 0, D3D11_MAP_READ, 0, Some(&mut mapped_row))
                .context("Map(marker staging row)")?;
        }

        let row_bytes = (self.window_size.0 * 4) as usize;
        // SAFETY: Map succeeded; row 0 has at least `window_size.0 * 4` bytes.
        let row = unsafe { std::slice::from_raw_parts(mapped_row.pData.cast::<u8>(), row_bytes) };
        let left = sample_tile_luma(row, 0, self.tile_size.0, self.color);
        let right = sample_tile_luma(row, self.tile_size.0, self.tile_size.0, self.color);

        let patches = (self.color != PresentationColor::Sdr709).then(|| {
            // The second row was copied in the same immediate-context batch.
            let row = unsafe {
                std::slice::from_raw_parts(
                    mapped_row
                        .pData
                        .cast::<u8>()
                        .add(mapped_row.RowPitch as usize),
                    row_bytes,
                )
            };
            std::array::from_fn(|tile| {
                std::array::from_fn(|i| {
                    let x = tile as u32 * self.tile_size.0
                        + (48 + 96 * i as u32) * self.tile_size.0 / 640;
                    let p = &row[x as usize * 4..][..4];
                    if self.color == PresentationColor::Pq2020 {
                        let packed = u32::from_le_bytes(p.try_into().unwrap());
                        [0, 10, 20].map(|shift| ((packed >> shift) & 1023u32) as u16)
                    } else {
                        [u16::from(p[2]), u16::from(p[1]), u16::from(p[0])]
                    }
                })
            })
        });
        // SAFETY: balances the successful Map above.
        unsafe {
            self.context.Unmap(staging_row, 0);
        }
        Ok(RenderedSamples {
            markers: [left, right],
            patches,
        })
    }

    pub(super) fn present_now(&mut self) -> (Instant, Instant, HRESULT) {
        let sync_interval = u32::from(self.vsync);
        let flags = if !self.vsync && self.use_tearing_present {
            DXGI_PRESENT_ALLOW_TEARING
        } else {
            DXGI_PRESENT(0)
        };
        let before = Instant::now();
        // SAFETY: valid swap chain on owning render thread.
        let mut hr = unsafe { self.swap_chain.Present(sync_interval, flags) };
        let mut after = Instant::now();
        if hr == DXGI_ERROR_INVALID_CALL && !self.vsync && self.use_tearing_present {
            self.use_tearing_present = false;
            let retry_before = Instant::now();
            // SAFETY: valid swap chain retrying without tearing flag.
            hr = unsafe { self.swap_chain.Present(0, DXGI_PRESENT(0)) };
            after = Instant::now();
            return (retry_before, after, hr);
        }
        (before, after, hr)
    }

    pub(super) fn used_tearing_present(&self) -> bool {
        self.use_tearing_present
    }
}

impl Drop for PresenterD3D {
    fn drop(&mut self) {
        // 1. Unregister CUDA graphics resources while D3D11 textures & device are still live.
        for slot in &mut self.slots {
            if let Some(tex) = slot.as_mut() {
                tex.unregister(&self.interop, &self.primary);
            }
        }
        // 2. Destroy our presentation CUDA stream while primary context is live.
        if !self.cuda_stream.is_null() {
            if let Ok(_current) = self.primary.enter() {
                // SAFETY: `cuda_stream` was created on this primary context.
                unsafe {
                    let _ = (self.primary.api.cuStreamSynchronize)(self.cuda_stream);
                    let _ = (self.primary.api.cuStreamDestroy_v2)(self.cuda_stream);
                }
            }
            self.cuda_stream = ptr::null_mut();
        }
        // 3. Clear D3D11 pipeline state before COM fields drop.
        // SAFETY: called on the D3D11 owning thread.
        unsafe {
            self.context.ClearState();
            self.context.Flush();
        }
    }
}

pub(super) fn set_thread_dpi_aware() {
    // SAFETY: thread-local DPI context call; does not change host display or process state.
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub(super) fn create_presentation_hwnd(
    width: u32,
    height: u32,
    playback: bool,
    parent: Option<HWND>,
) -> Result<WindowGuard> {
    use windows::Win32::UI::WindowsAndMessaging::{GetPropW, GetWindowThreadProcessId, WS_CHILD};
    if let Some(panel) = parent {
        let mut pid = 0;
        // The Windows client marks only its persistent playback panel before starting the helper.
        unsafe { GetWindowThreadProcessId(panel, Some(&mut pid)) };
        ensure!(
            pid != 0
                && unsafe { GetPropW(panel, w!("Noise.PlaybackHost")) }.0 as usize == pid as usize,
            "the playback host panel is unavailable"
        );
    }
    // SAFETY: passing None returns the current process module handle.
    let module = unsafe { GetModuleHandleW(None) }.context("GetModuleHandleW")?;
    let hinstance = HINSTANCE(module.0);
    ensure_window_class_registered(hinstance)?;

    let class_wide = to_wide_null(WINDOW_CLASS_NAME);
    let title_wide = to_wide_null(if playback {
        "Noise playback"
    } else {
        "NoiseRelay Decoded Presentation"
    });
    let ex_style = WS_EX_NOACTIVATE | WS_EX_NOPARENTNOTIFY;
    let style =
        (if parent.is_some() { WS_CHILD } else { WS_POPUP }) | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;

    // SAFETY: class is registered; WM_GETMINMAXINFO lifts the Win32 monitor clamp.
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            PCWSTR(class_wide.as_ptr()),
            PCWSTR(title_wide.as_ptr()),
            style,
            0,
            0,
            width as i32,
            height as i32,
            parent,
            None,
            Some(hinstance),
            None,
        )
    }
    .context("CreateWindowExW(presentation)")?;
    let window = WindowGuard { hwnd };
    if parent.is_some() {
        return Ok(window);
    }

    let disable_transitions = BOOL(1);
    // SAFETY: valid HWND and BOOL attribute buffer.
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&disable_transitions as *const BOOL).cast(),
            size_of::<BOOL>() as u32,
        )
    };
    let corner_pref: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_DONOTROUND;
    // SAFETY: valid HWND and attribute buffer; gracefully ignored on Windows 10.
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner_pref as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        )
    };

    // The test fixture stays behind existing windows. Explicit playback is visible
    // above normal windows on opening, without taking focus or setting topmost.
    // SAFETY: valid HWND created on this thread.
    unsafe {
        SetWindowPos(
            hwnd,
            Some(if playback {
                windows::Win32::UI::WindowsAndMessaging::HWND_TOP
            } else {
                HWND_BOTTOM
            }),
            0,
            0,
            width as i32,
            height as i32,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
    }
    .context("SetWindowPos(presentation)")?;
    pump_messages();

    let mut client = RECT::default();
    // SAFETY: valid HWND and local RECT.
    unsafe { GetClientRect(hwnd, &mut client) }.context("GetClientRect(presentation)")?;
    let cw = u32::try_from(client.right - client.left).context("negative client width")?;
    let ch = u32::try_from(client.bottom - client.top).context("negative client height")?;
    ensure!(
        cw == width && ch == height,
        "presentation window client size {cw}x{ch} != requested {width}x{height}"
    );
    Ok(window)
}

pub(super) fn fit_to_panel(
    child: HWND,
    panel: HWND,
    previous: &mut Option<(i32, i32)>,
) -> Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{GetParent, SWP_NOZORDER};
    // Both HWNDs may go away when the workspace closes; never detach into a top-level window.
    ensure!(
        unsafe { GetParent(child) }? == panel,
        "playback panel closed"
    );
    let mut rect = RECT::default();
    unsafe { GetClientRect(panel, &mut rect) }?;
    let size = (rect.right - rect.left, rect.bottom - rect.top);
    if *previous == Some(size) {
        return Ok(());
    }
    unsafe {
        SetWindowPos(
            child,
            None,
            0,
            0,
            size.0,
            size.1,
            SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW,
        )
    }?;
    *previous = Some(size);
    Ok(())
}

pub(super) fn flush_dwm_best_effort() {
    // SAFETY: flushes DWM composition queue.
    unsafe {
        let _ = DwmFlush();
    }
}

pub(super) fn post_wake(hwnd: HWND) {
    if !hwnd.is_invalid() {
        // SAFETY: `PostMessageW` is thread-safe.
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_WAKE, WPARAM(0), LPARAM(0));
        }
    }
}

pub(super) fn pump_messages() {
    let mut msg = MSG::default();
    // SAFETY: drains queued messages for this thread without blocking.
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

thread_local! {
    pub(super) static CLOSE_REQUESTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn wait_for_message(timeout_ms: u32) {
    // SAFETY: blocks until a Win32 message (including `WM_APP_WAKE`) arrives or timeout elapses.
    unsafe {
        let _ = MsgWaitForMultipleObjectsEx(None, timeout_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateWaitableTimerExW(
        timer_attributes: *const c_void,
        timer_name: *const u16,
        flags: u32,
        desired_access: u32,
    ) -> *mut c_void;
}

/// High-resolution one-shot Win32 waitable timer for sub-millisecond paced
/// presentation wakeups without altering global process timer resolution.
pub(super) struct WaitableTimer {
    handle: HANDLE,
}

impl WaitableTimer {
    pub(super) fn create() -> Option<Self> {
        // SAFETY: null security attributes and unnamed kernel timer handle; returns null on error.
        let raw = unsafe {
            let hi_res = CreateWaitableTimerExW(
                ptr::null(),
                ptr::null(),
                CREATE_WAITABLE_TIMER_MANUAL_RESET | CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            );
            if !hi_res.is_null() {
                hi_res
            } else {
                CreateWaitableTimerExW(
                    ptr::null(),
                    ptr::null(),
                    CREATE_WAITABLE_TIMER_MANUAL_RESET,
                    TIMER_ALL_ACCESS.0,
                )
            }
        };
        let handle = HANDLE(raw);
        if handle.is_invalid() {
            None
        } else {
            Some(Self { handle })
        }
    }

    /// Block until EITHER `duration` elapses on the high-resolution timer OR any
    /// Win32 message (including `WM_APP_WAKE` from a newly decoded frame) arrives.
    pub(super) fn wait_for_message_or_duration(&self, duration: Duration) {
        if duration.is_zero() {
            return;
        }
        let ticks_100ns = (duration.as_nanos() / 100).clamp(1, i64::MAX as u128) as i64;
        let due_time = -ticks_100ns;
        let fallback_ms = duration
            .as_millis()
            .saturating_add(2)
            .min(u128::from(u32::MAX - 1)) as u32;
        // SAFETY: valid owned timer handle; negative `due_time` requests a relative one-shot timer.
        let armed =
            unsafe { SetWaitableTimer(self.handle, &due_time, 0, None, None, false) }.is_ok();
        if armed {
            let handles = [self.handle];
            // SAFETY: waits for either the armed timer handle or any queued Win32 thread message.
            unsafe {
                let _ = MsgWaitForMultipleObjectsEx(
                    Some(&handles),
                    fallback_ms,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                );
            }
        } else {
            wait_for_message(fallback_ms);
        }
    }
}

impl Drop for WaitableTimer {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // SAFETY: closes the kernel timer handle created by `CreateWaitableTimerExW`.
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

fn ensure_window_class_registered(hinstance: HINSTANCE) -> Result<()> {
    let mut registered = CLASS_REGISTERED.lock().unwrap_or_else(|e| e.into_inner());
    if *registered {
        return Ok(());
    }
    let class_wide = to_wide_null(WINDOW_CLASS_NAME);
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: WNDCLASS_STYLES(0),
        lpfnWndProc: Some(window_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: Default::default(),
        hCursor: Default::default(),
        hbrBackground: Default::default(),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: PCWSTR(class_wide.as_ptr()),
        hIconSm: Default::default(),
    };
    // SAFETY: valid WNDCLASSEXW with NUL-terminated UTF-16 class name.
    let atom = unsafe { RegisterClassExW(&wc) };
    if atom == 0 {
        // SAFETY: reads thread-local Win32 error immediately after RegisterClassExW.
        let err = unsafe { GetLastError() };
        if err != ERROR_CLASS_ALREADY_EXISTS {
            bail!(
                "RegisterClassExW(presentation) failed with Win32 error {}",
                err.0
            );
        }
    }
    *registered = true;
    Ok(())
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_GETMINMAXINFO => {
            // SAFETY: DefWindowProcW populates defaults; lparam points to MINMAXINFO.
            unsafe {
                let _ = DefWindowProcW(hwnd, msg, wparam, lparam);
                let mmi = lparam.0 as *mut MINMAXINFO;
                if !mmi.is_null() {
                    (*mmi).ptMaxSize.x = (*mmi).ptMaxSize.x.max(MAX_TRACK_OVERRIDE);
                    (*mmi).ptMaxSize.y = (*mmi).ptMaxSize.y.max(MAX_TRACK_OVERRIDE);
                    (*mmi).ptMaxTrackSize.x = (*mmi).ptMaxTrackSize.x.max(MAX_TRACK_OVERRIDE);
                    (*mmi).ptMaxTrackSize.y = (*mmi).ptMaxTrackSize.y.max(MAX_TRACK_OVERRIDE);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_DPICHANGED => LRESULT(0),
        WM_CLOSE => {
            // Let the rendering thread release DXGI resources before DestroyWindow.
            CLOSE_REQUESTED.set(true);
            LRESULT(0)
        }
        WM_APP_WAKE => LRESULT(0),
        _ => {
            // SAFETY: standard default Win32 message dispatch.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

fn query_cuda_device_luid() -> Result<i64> {
    let api = mini_cuda::require_driver()?;
    // Device identification requires the driver, but no current CUDA context.
    cuda::check(unsafe { (api.cuInit)(0) }, "cuInit(presentation)")?;
    let mut luid = [0u8; 8];
    let mut node_mask = 0u32;
    // SAFETY: writes 8-byte Windows LUID and 4-byte node mask for CUDA device 0.
    cuda::check(
        unsafe { (api.cuDeviceGetLuid)(luid.as_mut_ptr(), &mut node_mask, 0) },
        "cuDeviceGetLuid(0)",
    )?;
    Ok(i64::from_le_bytes(luid))
}

fn select_adapter_by_luid(
    factory: &IDXGIFactory2,
    target_luid: i64,
) -> (Option<IDXGIAdapter1>, bool) {
    let mut first_hw: Option<IDXGIAdapter1> = None;
    let mut idx = 0u32;
    loop {
        // SAFETY: standard DXGI adapter enumeration.
        let adapter = match unsafe { factory.EnumAdapters1(idx) } {
            Ok(a) => a,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(_) => break,
        };
        idx += 1;
        // SAFETY: valid adapter.
        if let Ok(desc) = unsafe { adapter.GetDesc1() } {
            let luid =
                ((desc.AdapterLuid.HighPart as i64) << 32) | (desc.AdapterLuid.LowPart as i64);
            if luid == target_luid {
                return (Some(adapter), true);
            }
            let is_sw = (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0;
            if !is_sw && first_hw.is_none() {
                first_hw = Some(adapter);
            }
        }
    }
    (first_hw, false)
}

fn check_allow_tearing(factory: &IDXGIFactory2) -> bool {
    let Ok(factory5) = factory.cast::<IDXGIFactory5>() else {
        return false;
    };
    let mut allow = BOOL(0);
    // SAFETY: queries DXGI_FEATURE_PRESENT_ALLOW_TEARING into a 4-byte BOOL.
    let ok = unsafe {
        factory5.CheckFeatureSupport(
            DXGI_FEATURE_PRESENT_ALLOW_TEARING,
            (&mut allow as *mut BOOL).cast(),
            size_of::<BOOL>() as u32,
        )
    }
    .is_ok();
    ok && allow.as_bool()
}

pub(super) fn active_hdr_output_available() -> Result<bool> {
    let factory: IDXGIFactory2 = unsafe { CreateDXGIFactory1()? };
    let (adapter, matched) = select_adapter_by_luid(&factory, query_cuda_device_luid()?);
    let Some(adapter) = adapter.filter(|_| matched) else {
        return Ok(false);
    };
    Ok(active_hdr_origin(&adapter.cast()?)?.is_some())
}

fn active_hdr_origin(adapter: &IDXGIAdapter) -> Result<Option<(i32, i32)>> {
    for index in 0.. {
        let output = match unsafe { adapter.EnumOutputs(index) } {
            Ok(output) => output,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(e) => return Err(e.into()),
        };
        let Ok(output) = output.cast::<IDXGIOutput6>() else {
            continue;
        };
        let desc = unsafe { output.GetDesc1()? };
        if desc.AttachedToDesktop.as_bool()
            && desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
            && desc.BitsPerColor >= 10
        {
            return Ok(Some((
                desc.DesktopCoordinates.left,
                desc.DesktopCoordinates.top,
            )));
        }
    }
    Ok(None)
}

// Move only our own playback window. The OS owns the output's colour mode.
fn move_to_active_hdr_output(device: &IDXGIDevice1, hwnd: HWND) -> Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{SWP_NOSIZE, SWP_NOZORDER};
    let adapter = unsafe { device.GetAdapter()? };
    let (x, y) = active_hdr_origin(&adapter)?
        .context("no active 10-bit HDR10/PQ output on the presentation adapter")?;
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )?
    };
    Ok(())
}

fn create_swap_chain(
    factory: &IDXGIFactory2,
    device: &ID3D11Device,
    hwnd: HWND,
    width: u32,
    height: u32,
    allow_tearing: bool,
    format: DXGI_FORMAT,
) -> Result<(IDXGISwapChain1, bool)> {
    let make_desc = |flags: u32| DXGI_SWAP_CHAIN_DESC1 {
        Width: width,
        Height: height,
        Format: format,
        Stereo: BOOL(0),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: SWAP_CHAIN_BUFFERS,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        AlphaMode: DXGI_ALPHA_MODE_IGNORE,
        Flags: flags,
    };

    if allow_tearing {
        let desc = make_desc(DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32);
        // SAFETY: valid factory, device, HWND, and windowed flip-discard descriptor.
        if let Ok(sc) = unsafe { factory.CreateSwapChainForHwnd(device, hwnd, &desc, None, None) } {
            return Ok((sc, true));
        }
    }

    let desc = make_desc(0);
    // SAFETY: valid factory, device, HWND, and windowed flip-discard descriptor.
    let sc = unsafe { factory.CreateSwapChainForHwnd(device, hwnd, &desc, None, None) }
        .context("CreateSwapChainForHwnd(presentation)")?;
    Ok((sc, false))
}

fn query_display_info(hwnd: HWND) -> (Option<String>, Option<u32>) {
    // SAFETY: valid HWND.
    let hmonitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY) };
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: MONITORINFOEXW starts with MONITORINFO and cbSize is set.
    let ok =
        unsafe { GetMonitorInfoW(hmonitor, (&mut info as *mut MONITORINFOEXW).cast()) }.as_bool();
    if !ok {
        return (None, None);
    }
    let name = utf16_z_to_string(&info.szDevice);
    // SAFETY: zeroed DEVMODEW with dmSize set; read-only display query.
    let mut devmode: DEVMODEW = unsafe { zeroed() };
    devmode.dmSize = size_of::<DEVMODEW>() as u16;
    let refresh = unsafe {
        EnumDisplaySettingsExW(
            PCWSTR(info.szDevice.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut devmode,
            ENUM_DISPLAY_SETTINGS_FLAGS(0),
        )
    }
    .as_bool()
    .then_some(devmode.dmDisplayFrequency)
    .filter(|&hz| hz > 0);
    ((!name.is_empty()).then_some(name), refresh)
}

pub(super) fn compile_shader(label: &str, entry: PCSTR, target: PCSTR) -> Result<ID3DBlob> {
    let mut code = None;
    let mut errors = None;
    // SAFETY: `SHADER_SOURCE` is valid UTF-8 HLSL with known length; entry/target are NUL-terminated.
    let res = unsafe {
        D3DCompile(
            SHADER_SOURCE.as_ptr().cast(),
            SHADER_SOURCE.len(),
            s!("present.hlsl"),
            None,
            None,
            entry,
            target,
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(err) = res {
        let diag = errors
            .as_ref()
            .map(|blob| String::from_utf8_lossy(blob_bytes(blob)).trim().to_owned())
            .filter(|s| !s.is_empty());
        match diag {
            Some(msg) => bail!("D3DCompile({label}) failed: {err}: {msg}"),
            None => bail!("D3DCompile({label}) failed: {err}"),
        }
    }
    code.ok_or_else(|| anyhow!("D3DCompile({label}) returned no bytecode blob"))
}

pub(super) fn blob_bytes(blob: &ID3DBlob) -> &[u8] {
    // SAFETY: `ID3DBlob` guarantees pointer validity for `GetBufferSize()` bytes.
    unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    }
}

fn sample_tile_luma(
    bgra_row: &[u8],
    tile_x_offset: u32,
    tile_width: u32,
    color: PresentationColor,
) -> [u8; MARKER_CELLS] {
    let mut out = [0u8; MARKER_CELLS];
    for (i, sample) in out.iter_mut().enumerate() {
        let x = tile_x_offset + marker_sample_x(i as u32, tile_width);
        let p = &bgra_row[(x * 4) as usize..(x * 4 + 4) as usize];
        if color == PresentationColor::Pq2020 {
            // HDR markers are neutral 1 or 400 cd/m2. In the RGB10 PQ backbuffer
            // their full-range codes are ~153 and ~668 respectively.
            let packed = u32::from_le_bytes(p.try_into().unwrap());
            let gray = ((packed & 1023) + ((packed >> 10) & 1023) + ((packed >> 20) & 1023)) / 3;
            *sample = match gray {
                0..=290 => 0,
                500.. => 255,
                _ => 128,
            };
            continue;
        }
        let (b, g, r) = (u32::from(p[0]), u32::from(p[1]), u32::from(p[2]));
        // BT.601 integer luma weights summing to 256 (matches window_capture/pool.rs).
        *sample = ((77 * r + 150 * g + 29 * b + 128) >> 8).min(255) as u8;
    }
    out
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn utf16_z_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}
#[cfg(test)]
mod aspect_tests {
    use super::image_rect;

    #[test]
    fn embedded_video_fits_display_after_dxgi_stretches_the_buffer() {
        let buffer = (640, 360);
        assert_eq!(
            super::playback_rect(buffer, (640, 430), (640, 430)),
            [0, 0, 640, 360]
        );
        assert_eq!(
            super::playback_rect(buffer, (400, 400), (1920, 1080)),
            [0, 78, 640, 203]
        );
        assert_eq!(
            super::playback_rect(buffer, (400, 400), (1080, 1920)),
            [140, 0, 360, 360]
        );
        assert_eq!(super::playback_rect(buffer, (0, 0), (640, 430)), [0; 4]);
    }

    #[test]
    fn portrait_and_ultrawide_tiles_preserve_the_source_aspect() {
        assert_eq!(image_rect((640, 360), (3840, 2160)), [0, 0, 640, 360]);
        assert_eq!(image_rect((640, 360), (720, 1280)), [219, 0, 202, 360]);
        assert_eq!(image_rect((640, 360), (3840, 1080)), [0, 90, 640, 180]);
        assert_eq!(image_rect((0, 180), (640, 360)), [0; 4]);
        assert_eq!(image_rect((640, 240), (640, 360)), [107, 0, 426, 240]);
        assert_eq!(image_rect((640, 240), (1280, 360)), [0, 30, 640, 180]);
    }
}
