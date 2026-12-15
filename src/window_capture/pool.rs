//! Windows Graphics Capture of exactly one window created by this process.
//!
//! Scope rules enforced here:
//! - the only capture targets are typed borrows of a `GeneratedWindow` or a
//!   `PresentationSink` created by this process (no raw HWND constructor);
//! - that HWND must be a live window owned by the current process (PID + class check)
//!   with exact expected borderless physical geometry;
//! - nothing enumerates windows, monitors or offers a picker;
//! - cursor and secondary windows are excluded when the installed WinRT allows it;
//! - no GDI/BitBlt or desktop duplication path exists.
//!
//! Threading: `WindowPool` is created and used on one capture thread (it is `!Send`
//! because it owns the immediate context and the apartment guard). The frame pool is
//! free-threaded; its `FrameArrived` handler only takes the frame and timestamps it,
//! then hands it over a bounded channel. All D3D11 context work happens in `next`.

use super::texture::tex2d;
#[cfg(feature = "native-nvidia")]
use std::ffi::c_void;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::time::{Duration, Instant};

#[cfg(feature = "native-nvidia")]
use crate::native_video::decoder::PresentationSink;
use anyhow::{Context, Result, anyhow, bail, ensure};
use windows::Foundation::TimeSpan;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, HWND, POINT, RECT, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetClientRect, GetWindowThreadProcessId, IsWindow,
};
use windows::core::{IInspectable, Interface};

use super::generated::GeneratedWindow;

/// Marker geometry in the 640x360 reference frame.
const MARKER_CELLS: usize = 32;
const REF_W: u32 = 640;
const REF_H: u32 = 360;
const MARKER_X0: u32 = 8;
const MARKER_DX: u32 = 16;
const MARKER_Y: u32 = 8;
/// WinRT frame pool buffers; also bounds the handoff channel.
#[cfg(feature = "native-nvidia")]
const POOL_BUFFERS: i32 = 2;
/// `TimeSpan` ticks per second (100 ns units).
const TICKS_PER_SEC: i64 = 10_000_000;

/// One captured frame. Holds the WinRT frame so `texture` stays valid and the pool
/// buffer is not reused until this value is dropped.
pub(super) struct Captured {
    #[cfg(feature = "native-nvidia")]
    pub(super) texture: ID3D11Texture2D,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) marker: [u8; MARKER_CELLS],
    pub(super) arrived: Instant,
    pub(super) observed: Instant,
    pub(super) system_relative_100ns: i64,
    frame: Direct3D11CaptureFrame,
}

impl Drop for Captured {
    fn drop(&mut self) {
        // Return the buffer to the pool promptly rather than waiting for COM release order.
        let _ = self.frame.Close();
    }
}

/// Verified, opaque capture target constructed exclusively from a typed
/// `&PresentationSink` borrow after checking PID, window class, and geometry.
#[cfg(feature = "native-nvidia")]
pub(super) struct VerifiedSinkTarget {
    hwnd_raw: usize,
    class_name: &'static str,
    width: u32,
    height: u32,
    tile_width: u32,
    expected_scenes: [u8; 2],
    tracks: [u8; 2],
}

#[cfg(feature = "native-nvidia")]
impl VerifiedSinkTarget {
    pub(super) fn window_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub(super) fn tile_size(&self) -> (u32, u32) {
        (self.tile_width, self.height)
    }

    pub(super) fn expected_scenes(&self) -> [u8; 2] {
        self.expected_scenes
    }

    pub(super) fn tracks(&self) -> [u8; 2] {
        self.tracks
    }

    pub(super) fn class_name(&self) -> &'static str {
        self.class_name
    }
}

/// Verify a `PresentationSink` window on the caller thread (PID, window class,
/// and exact borderless physical geometry) and return an opaque `Send` token
/// for `WindowPool::open_verified_sink` on the observer thread.
#[cfg(feature = "native-nvidia")]
pub(super) fn verify_presentation_sink(sink: &PresentationSink) -> Result<VerifiedSinkTarget> {
    let (tile_width, tile_height) = sink.tile_size();
    let (width, height) = sink.window_size();
    ensure!(
        width == tile_width * 2 && height == tile_height,
        "presentation sink size {width}x{height} != 2x tile size {tile_width}x{tile_height}"
    );
    ensure!(
        width > 0 && height > 0 && width <= 16384 && height <= 16384,
        "presentation capture size {width}x{height} out of range"
    );
    let hwnd = sink.hwnd();
    let class_name = sink.class_name();
    verify_own_window(hwnd)?;
    verify_window_class(hwnd, class_name)?;
    verify_geometry_physical(hwnd, width, height)?;
    Ok(VerifiedSinkTarget {
        hwnd_raw: hwnd.0 as usize,
        class_name,
        width,
        height,
        tile_width,
        expected_scenes: sink.expected_scenes(),
        tracks: sink.tracks(),
    })
}

/// A frame of the content size with its texture ([`WindowPool::next_texture`]).
struct NextTexture {
    frame: Direct3D11CaptureFrame,
    arrived: Instant,
    system_relative_100ns: i64,
    texture: ID3D11Texture2D,
    desc: D3D11_TEXTURE2D_DESC,
}

/// Dual-tile marker readback from one WGC frame of the side-by-side presentation
/// sink. The underlying WinRT frame is closed immediately after row readback.
#[cfg(feature = "native-nvidia")]
pub(super) struct CapturedDualTile {
    pub(super) left_marker: [u8; MARKER_CELLS],
    pub(super) right_marker: [u8; MARKER_CELLS],
    pub(super) arrived: Instant,
    pub(super) observed: Instant,
    pub(super) system_relative_100ns: i64,
}

/// Outcome of each optional session/pool setting on the installed WinRT.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub(super) struct PoolTelemetry {
    pub frame_pool_buffers: i32,
    /// Requested `MinUpdateInterval` in 100 ns ticks.
    pub(super) min_update_interval_requested: i64,
    /// Value read back after setting, if the property exists.
    pub(super) min_update_interval_applied: Option<i64>,
    /// Error text when setting/reading `MinUpdateInterval` failed (unsupported or refused).
    pub(super) min_update_interval_error: Option<String>,
    pub(super) secondary_windows_disable_error: Option<String>,
    /// Frames dropped in the handler because the consumer had not taken the previous ones.
    pub(super) handler_dropped: u64,
    /// Frames discarded because their content size differed from width×height.
    pub(super) size_mismatch_dropped: u64,
}

/// COM/WinRT apartment for the capture thread; uninitialises only if we initialised.
pub(super) struct Apartment {
    owned: bool,
}

impl Apartment {
    pub(super) fn enter() -> Result<Self> {
        // SAFETY: plain apartment init on the current thread; balanced in Drop.
        match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => Ok(Self { owned: true }),
            // Thread already in an STA: keep it, the free-threaded pool does not need MTA.
            Err(e) if e.code() == RPC_E_CHANGED_MODE => Ok(Self { owned: false }),
            Err(e) => Err(anyhow!(e).context("RoInitialize(MTA) failed")),
        }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: balances the successful RoInitialize in `enter` on this thread.
            unsafe { RoUninitialize() };
        }
    }
}

/// Small CPU-readable staging texture, reallocated only when a larger region is needed.
struct Staging {
    texture: ID3D11Texture2D,
    width: u32,
    height: u32,
}

pub(super) struct WindowPool {
    // Field order is drop order after `Drop::drop`; the apartment must go last.
    rx: Receiver<(Direct3D11CaptureFrame, Instant)>,
    staging: Option<Staging>,
    session: GraphicsCaptureSession,
    frame_pool: Direct3D11CaptureFramePool,
    arrived_token: i64,
    accepting_frames: std::sync::Arc<std::sync::Mutex<bool>>,
    _item: GraphicsCaptureItem,
    _winrt_device: IDirect3DDevice,
    context: ID3D11DeviceContext,
    device: ID3D11Device,
    hwnd: HWND,
    width: u32,
    height: u32,
    adapter_name: String,
    adapter_luid: i64,
    telemetry: PoolTelemetry,
    dropped: std::sync::Arc<std::sync::atomic::AtomicU64>,
    _apartment: Apartment,
}

impl WindowPool {
    /// Start capturing `window` (and only it). `width`/`height` must equal the window's
    /// client size, and the client area must coincide with the captured frame (borderless
    /// window, no DWM frame). `fps` sets the requested `MinUpdateInterval`; 0 requests 0.
    pub(super) fn open(
        window: &GeneratedWindow,
        width: u32,
        height: u32,
        fps: u32,
        buffers: i32,
    ) -> Result<Self> {
        let (x0, x1, _) = marker_span(width, height);
        Self::open_guarded(
            window.hwnd(),
            window.class_name(),
            width,
            height,
            fps,
            x1 - x0,
            buffers,
        )
    }

    /// Start capturing a verified `PresentationSink` side-by-side window (and only it)
    /// with cursor excluded, secondary windows excluded, and unthrottled WGC delivery.
    #[cfg(feature = "native-nvidia")]
    pub(super) fn open_verified_sink(target: &VerifiedSinkTarget) -> Result<Self> {
        let (x0, x1, _) = dual_marker_span(target.tile_width, target.height);
        Self::open_guarded(
            HWND(target.hwnd_raw as *mut c_void),
            target.class_name,
            target.width,
            target.height,
            0,
            x1 - x0,
            POOL_BUFFERS,
        )
    }

    fn open_guarded(
        hwnd: HWND,
        expected_class: &str,
        width: u32,
        height: u32,
        fps: u32,
        staging_width: u32,
        buffers: i32,
    ) -> Result<Self> {
        ensure!(width > 0 && height > 0, "capture size must be non-zero");
        ensure!(
            width <= 16384 && height <= 16384,
            "capture size {width}x{height} too large"
        );
        verify_own_window(hwnd)?;
        verify_window_class(hwnd, expected_class)?;
        verify_geometry_physical(hwnd, width, height)?;

        let apartment = Apartment::enter()?;
        ensure!(
            GraphicsCaptureSession::IsSupported().unwrap_or(false),
            "Windows Graphics Capture is not supported on this system"
        );

        let (device, context) = create_device()?;
        let dxgi: IDXGIDevice = device.cast().context("ID3D11Device -> IDXGIDevice")?;
        // SAFETY: valid DXGI device; returns its adapter description by value.
        let adesc = unsafe { dxgi.GetAdapter().and_then(|a| a.GetDesc()) }
            .context("adapter description")?;
        let name_len = adesc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(adesc.Description.len());
        let adapter_name = String::from_utf16_lossy(&adesc.Description[..name_len]);
        let adapter_luid =
            ((adesc.AdapterLuid.HighPart as i64) << 32) | adesc.AdapterLuid.LowPart as i64;

        // SAFETY: valid DXGI device.
        let inspectable: IInspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .context("CreateDirect3D11DeviceFromDXGIDevice")?;
        let winrt_device: IDirect3DDevice = inspectable.cast()?;

        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .context("GraphicsCaptureItem interop factory")?;
        // SAFETY: hwnd verified above as a live window of this process and expected class.
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd) }
            .context("CreateForWindow on generated window")?;
        let item_size = item.Size()?;
        ensure!(
            item_size.Width as u32 == width && item_size.Height as u32 == height,
            "capture item size {}x{} differs from requested {width}x{height}; \
             the generated window must be borderless with client size == capture size",
            item_size.Width,
            item_size.Height
        );

        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            buffers,
            SizeInt32 {
                Width: width as i32,
                Height: height as i32,
            },
        )
        .context("CreateFreeThreaded frame pool")?;

        let (tx, rx) = sync_channel::<(Direct3D11CaptureFrame, Instant)>(buffers as usize);
        let dropped = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let accepting_frames = std::sync::Arc::new(std::sync::Mutex::new(true));
        let arrived_token = frame_pool
            .FrameArrived(&windows::Foundation::TypedEventHandler::<
                Direct3D11CaptureFramePool,
                IInspectable,
            >::new(frame_handler(
                tx,
                dropped.clone(),
                accepting_frames.clone(),
            )))
            .context("FrameArrived registration")?;

        let session = frame_pool
            .CreateCaptureSession(&item)
            .context("CreateCaptureSession")?;
        session
            .SetIsCursorCaptureEnabled(false)
            .context("excluding the system cursor from the synthetic fixture")?;
        let mut telemetry = PoolTelemetry {
            frame_pool_buffers: buffers,
            secondary_windows_disable_error: session
                .SetIncludeSecondaryWindows(false)
                .err()
                .map(|e| e.to_string()),
            ..PoolTelemetry::default()
        };
        apply_min_update_interval(&session, fps, &mut telemetry);

        let mut pool = Self {
            rx,
            staging: None,
            session,
            frame_pool,
            arrived_token,
            accepting_frames,
            _item: item,
            _winrt_device: winrt_device,
            context,
            device,
            hwnd,
            width,
            height,
            adapter_name,
            adapter_luid,
            telemetry,
            dropped,
            _apartment: apartment,
        };
        // Pre-allocate the marker staging row so the first frame pays no allocation.
        pool.ensure_staging(staging_width, 1)?;
        pool.session.StartCapture().context("StartCapture")?;
        Ok(pool)
    }

    /// Wait up to `timeout` for the next frame. `Ok(None)` on timeout; `Err` if the
    /// window is gone or a D3D call fails.
    pub(super) fn next(&mut self, timeout: Duration) -> Result<Option<Captured>> {
        let deadline = Instant::now() + timeout;
        let Some(NextTexture { frame, arrived, system_relative_100ns, texture, desc }) =
            self.next_texture(deadline, "generated window was destroyed")?
        else {
            return Ok(None);
        };
        ensure!(
            desc.Width >= self.width && desc.Height >= self.height,
            "captured texture {}x{} smaller than content {}x{}",
            desc.Width,
            desc.Height,
            self.width,
            self.height
        );
        let marker = self.read_marker(&texture)?;
        let observed = Instant::now();
        Ok(Some(Captured {
            #[cfg(feature = "native-nvidia")]
            texture,
            width: self.width,
            height: self.height,
            marker,
            arrived,
            observed,
            system_relative_100ns,
            frame,
        }))
    }

    /// Wait until `deadline` for the next frame of the content size (frames
    /// of another size are dropped): the frame, its arrival, its system
    /// time, and its texture with that texture's description. `Ok(None)` on
    /// timeout; `destroyed` is the error once the window is gone.
    fn next_texture(&mut self, deadline: Instant, destroyed: &'static str) -> Result<Option<NextTexture>> {
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let (frame, arrived) = match self.rx.recv_timeout(remaining) {
                Ok(v) => v,
                Err(RecvTimeoutError::Timeout) => {
                    // SAFETY: IsWindow accepts any handle value.
                    ensure!(unsafe { IsWindow(Some(self.hwnd)) }.as_bool(), destroyed);
                    return Ok(None);
                }
                Err(RecvTimeoutError::Disconnected) => bail!("capture frame handler disconnected"),
            };
            let size = frame.ContentSize()?;
            if size.Width as u32 != self.width || size.Height as u32 != self.height {
                self.telemetry.size_mismatch_dropped += 1;
                let _ = frame.Close();
                if Instant::now() >= deadline {
                    return Ok(None);
                }
                continue;
            }
            let system_relative_100ns = frame.SystemRelativeTime()?.Duration;
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            // SAFETY: WGC surfaces are backed by ID3D11Texture2D.
            let texture: ID3D11Texture2D =
                unsafe { access.GetInterface() }.context("surface -> ID3D11Texture2D")?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: valid texture, out-pointer to a local.
            unsafe { texture.GetDesc(&mut desc) };
            return Ok(Some(NextTexture { frame, arrived, system_relative_100ns, texture, desc }));
        }
    }

    #[cfg(feature = "native-nvidia")]
    pub(super) fn device(&self) -> &ID3D11Device {
        &self.device
    }

    #[cfg(feature = "native-nvidia")]
    pub(super) fn context(&self) -> &ID3D11DeviceContext {
        &self.context
    }

    pub(super) fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    pub(super) fn adapter_luid(&self) -> i64 {
        self.adapter_luid
    }

    pub(super) fn telemetry(&self) -> PoolTelemetry {
        let mut t = self.telemetry.clone();
        t.handler_dropped = self.dropped.load(std::sync::atomic::Ordering::Relaxed);
        t
    }

    /// Ensure the staging texture covers at least `w`×`h`. Usable later for full-surface
    /// readback; only grows.
    fn ensure_staging(&mut self, w: u32, h: u32) -> Result<&Staging> {
        let fits = self
            .staging
            .as_ref()
            .is_some_and(|s| s.width >= w && s.height >= h);
        if !fits {
            let (cw, ch) = self
                .staging
                .as_ref()
                .map_or((0, 0), |s| (s.width, s.height));
            let desc = tex2d(
                w.max(cw),
                h.max(ch),
                DXGI_FORMAT_B8G8R8A8_UNORM,
                D3D11_USAGE_STAGING,
                0,
                D3D11_CPU_ACCESS_READ.0 as u32,
            );
            let mut tex = None;
            // SAFETY: valid descriptor and out-pointer.
            unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut tex)) }
                .context("create staging texture")?;
            self.staging = Some(Staging {
                texture: tex.ok_or_else(|| anyhow!("CreateTexture2D returned no texture"))?,
                width: desc.Width,
                height: desc.Height,
            });
        }
        Ok(self.staging.as_ref().expect("staging set above"))
    }

    /// Copy the single marker row into staging, map it, and sample the 32 cell centres.
    fn read_marker(&mut self, src: &ID3D11Texture2D) -> Result<[u8; MARKER_CELLS]> {
        let (x0, x1, y) = marker_span(self.width, self.height);
        let staging = self.ensure_staging(x1 - x0, 1)?.texture.clone();
        let region = D3D11_BOX {
            left: x0,
            top: y,
            front: 0,
            right: x1,
            bottom: y + 1,
            back: 1,
        };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: both textures are BGRA on the same device; the box lies inside `src`
        // (checked by marker_span against width/height <= texture size).
        unsafe {
            self.context
                .CopySubresourceRegion(&staging, 0, 0, 0, 0, src, 0, Some(&region));
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .context("map marker staging")?;
        }
        let row_bytes = ((x1 - x0) * 4) as usize;
        // SAFETY: Map succeeded; row 0 has at least `staging.width*4 >= row_bytes` bytes.
        let row = unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, row_bytes) };
        let mut out = [0u8; MARKER_CELLS];
        for (i, v) in out.iter_mut().enumerate() {
            let x = marker_x(i as u32, self.width) - x0;
            let p = &row[(x * 4) as usize..(x * 4 + 4) as usize];
            let (b, g, r) = (p[0] as u32, p[1] as u32, p[2] as u32);
            // BT.601 luma, integer weights summing to 256.
            *v = ((77 * r + 150 * g + 29 * b + 128) >> 8).min(255) as u8;
        }
        // SAFETY: matches the successful Map above.
        unsafe { self.context.Unmap(&staging, 0) };
        Ok(out)
    }

    /// Wait up to `timeout` for the next side-by-side WGC frame, read the single
    /// marker row spanning both tiles in one staging copy, and close the WinRT
    /// frame immediately so the 2-buffer pool never stalls.
    #[cfg(feature = "native-nvidia")]
    pub(super) fn next_dual_tile(
        &mut self,
        timeout: Duration,
        tile_width: u32,
    ) -> Result<Option<CapturedDualTile>> {
        ensure!(
            self.width == tile_width * 2,
            "dual-tile readback width {} != 2x tile_width {tile_width}",
            self.width
        );
        let deadline = Instant::now() + timeout;
        let Some(NextTexture { frame, arrived, system_relative_100ns, texture, desc }) =
            self.next_texture(deadline, "presentation window was destroyed")?
        else {
            return Ok(None);
        };
        let read_res = if desc.Width < self.width || desc.Height < self.height {
            Err(anyhow!(
                "captured texture {}x{} smaller than content {}x{}",
                desc.Width,
                desc.Height,
                self.width,
                self.height
            ))
        } else {
            self.read_dual_marker(&texture, tile_width)
        };
        let observed = Instant::now();
        // Return the WGC frame buffer immediately before returning to the caller.
        let _ = frame.Close();
        let (left_marker, right_marker) = read_res?;
        Ok(Some(CapturedDualTile {
            left_marker,
            right_marker,
            arrived,
            observed,
            system_relative_100ns,
        }))
    }

    #[cfg(feature = "native-nvidia")]
    pub(super) fn window_alive(&self) -> bool {
        // SAFETY: IsWindow accepts any handle value.
        unsafe { IsWindow(Some(self.hwnd)) }.as_bool()
    }

    #[cfg(feature = "native-nvidia")]
    fn read_dual_marker(
        &mut self,
        src: &ID3D11Texture2D,
        tile_width: u32,
    ) -> Result<([u8; MARKER_CELLS], [u8; MARKER_CELLS])> {
        let (x0, x1, y) = dual_marker_span(tile_width, self.height);
        let staging = self.ensure_staging(x1 - x0, 1)?.texture.clone();
        let region = D3D11_BOX {
            left: x0,
            top: y,
            front: 0,
            right: x1,
            bottom: y + 1,
            back: 1,
        };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: both textures are BGRA on the same device; `region` is inside `src`.
        unsafe {
            self.context
                .CopySubresourceRegion(&staging, 0, 0, 0, 0, src, 0, Some(&region));
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .context("map dual-tile marker staging")?;
        }
        let row_bytes = ((x1 - x0) * 4) as usize;
        // SAFETY: Map succeeded; row 0 has at least `staging.width * 4 >= row_bytes` bytes.
        let row = unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, row_bytes) };
        let sample_tile = |tile_x_offset: u32| {
            let mut out = [0u8; MARKER_CELLS];
            for (i, v) in out.iter_mut().enumerate() {
                let x = tile_x_offset + marker_x(i as u32, tile_width) - x0;
                let p = &row[(x * 4) as usize..(x * 4 + 4) as usize];
                let (b, g, r) = (p[0] as u32, p[1] as u32, p[2] as u32);
                // BT.601 luma, integer weights summing to 256.
                *v = ((77 * r + 150 * g + 29 * b + 128) >> 8).min(255) as u8;
            }
            out
        };
        let left = sample_tile(0);
        let right = sample_tile(tile_width);
        // SAFETY: matches the successful Map above.
        unsafe { self.context.Unmap(&staging, 0) };
        Ok((left, right))
    }
}

impl Drop for WindowPool {
    fn drop(&mut self) {
        // A free-threaded callback can already have been dispatched. Finish
        // any active TryGetNextFrame before closing its session and pool.
        *self
            .accepting_frames
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = false;
        let _ = self.frame_pool.RemoveFrameArrived(self.arrived_token);
        let _ = self.session.Close();
        while let Ok((frame, _)) = self.rx.try_recv() {
            let _ = frame.Close();
        }
        let _ = self.frame_pool.Close();
        // SAFETY: context belongs to this thread's device; drop any pending GPU work refs.
        unsafe { self.context.ClearState() };
    }
}

fn frame_handler(
    tx: SyncSender<(Direct3D11CaptureFrame, Instant)>,
    dropped: std::sync::Arc<std::sync::atomic::AtomicU64>,
    accepting: std::sync::Arc<std::sync::Mutex<bool>>,
) -> impl Fn(
    windows::core::Ref<Direct3D11CaptureFramePool>,
    windows::core::Ref<IInspectable>,
) -> windows::core::Result<()>
+ Send
+ 'static {
    move |sender, _| {
        let running = accepting.lock().unwrap_or_else(|e| e.into_inner());
        if !*running {
            return Ok(());
        }
        let pool = sender.ok()?;
        let frame = pool.TryGetNextFrame()?;
        let arrived = Instant::now();
        match tx.try_send((frame, arrived)) {
            Ok(()) => {}
            Err(TrySendError::Full((f, _)) | TrySendError::Disconnected((f, _))) => {
                dropped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let _ = f.Close();
            }
        }
        Ok(())
    }
}

fn apply_min_update_interval(session: &GraphicsCaptureSession, fps: u32, t: &mut PoolTelemetry) {
    let requested = if fps == 0 {
        0
    } else {
        TICKS_PER_SEC / fps as i64
    };
    t.min_update_interval_requested = requested;
    let mut errors = Vec::new();
    if let Err(e) = session.SetMinUpdateInterval(TimeSpan {
        Duration: requested,
    }) {
        errors.push(format!("set {requested}: {e}"));
        // Retry with zero (no throttle) if the explicit period was rejected.
        if requested != 0
            && let Err(e) = session.SetMinUpdateInterval(TimeSpan { Duration: 0 })
        {
            errors.push(format!("set 0: {e}"));
        }
    }
    match session.MinUpdateInterval() {
        Ok(v) => t.min_update_interval_applied = Some(v.Duration),
        Err(e) => errors.push(format!("get: {e}")),
    }
    if !errors.is_empty() {
        t.min_update_interval_error = Some(errors.join("; "));
    }
}

fn verify_own_window(hwnd: HWND) -> Result<()> {
    ensure!(!hwnd.is_invalid(), "generated window handle is null");
    // SAFETY: IsWindow/GetWindowThreadProcessId accept any handle value.
    ensure!(
        unsafe { IsWindow(Some(hwnd)) }.as_bool(),
        "generated window handle is not a window"
    );
    let mut pid = 0u32;
    let tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let me = unsafe { GetCurrentProcessId() };
    ensure!(
        tid != 0 && pid == me,
        "capture target belongs to pid {pid}, not this process ({me})"
    );
    Ok(())
}

fn verify_window_class(hwnd: HWND, expected_class: &str) -> Result<()> {
    let mut buf = [0u16; 256];
    // SAFETY: GetClassNameW writes at most `buf.len()` UTF-16 units and returns the length.
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    ensure!(len > 0, "GetClassNameW failed for capture target");
    let actual = String::from_utf16_lossy(&buf[..len as usize]);
    ensure!(
        actual == expected_class,
        "capture target window class {actual:?} != expected {expected_class:?}"
    );
    Ok(())
}

fn verify_geometry_physical(hwnd: HWND, width: u32, height: u32) -> Result<()> {
    // GetClientRect/ClientToScreen and DWM bounds must use the same
    // physical pixels even when this process was started by a scaled shell.
    let previous_dpi =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    ensure!(
        !previous_dpi.0.is_null(),
        "cannot check window geometry in physical pixels"
    );
    let geometry = verify_geometry(hwnd, width, height);
    unsafe { SetThreadDpiAwarenessContext(previous_dpi) };
    geometry
}

/// Require client area == captured frame bounds (borderless, no DWM shadow region) and
/// client size == requested size, so frame pixel (0,0) is client (0,0).
fn verify_geometry(hwnd: HWND, width: u32, height: u32) -> Result<()> {
    let mut client = RECT::default();
    // SAFETY: valid hwnd, out-pointer to local.
    unsafe { GetClientRect(hwnd, &mut client) }.context("GetClientRect")?;
    let (cw, ch) = (
        (client.right - client.left) as u32,
        (client.bottom - client.top) as u32,
    );
    ensure!(
        cw == width && ch == height,
        "generated window client size {cw}x{ch} != capture size {width}x{height}"
    );
    let mut origin = POINT::default();
    // SAFETY: valid hwnd, out-pointer to local.
    ensure!(
        unsafe { ClientToScreen(hwnd, &mut origin) }.as_bool(),
        "ClientToScreen failed"
    );
    let mut bounds = RECT::default();
    // SAFETY: DWMWA_EXTENDED_FRAME_BOUNDS writes a RECT.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut bounds as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
    }
    .context("DwmGetWindowAttribute(EXTENDED_FRAME_BOUNDS)")?;
    ensure!(
        bounds.left == origin.x && bounds.top == origin.y,
        "client origin ({},{}) not at captured frame origin ({},{}); generated window must be borderless",
        origin.x,
        origin.y,
        bounds.left,
        bounds.top
    );
    Ok(())
}

#[cfg(feature = "native-nvidia")]
fn cuda_adapter() -> Result<windows::Win32::Graphics::Dxgi::IDXGIAdapter> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    let luid = crate::native_video::adapter_luid()?;
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }?;
    for index in 0.. {
        let adapter = unsafe { factory.EnumAdapters1(index) }
            .with_context(|| format!("no DXGI adapter for CUDA LUID {luid:#x}"))?;
        let id = unsafe { adapter.GetDesc1() }?.AdapterLuid;
        if ((i64::from(id.HighPart) << 32) | i64::from(id.LowPart)) == luid {
            return Ok(adapter.cast()?);
        }
    }
    Err(anyhow!("no DXGI adapter for CUDA LUID {luid:#x}"))
}

/// Check native sharing without opening a capture or retaining a CUDA
/// context. A working default adapter on a hybrid PC cannot establish
/// that D3D11 interop is available on the encoder's device.
#[cfg(feature = "native-nvidia")]
pub fn check_native_capture_device() -> Result<()> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter, IDXGIFactory1,
    };
    // Enumerate before loading CUDA. A machine with no working NVIDIA
    // D3D11 device cannot share natively, even if its integrated GPU works.
    // SAFETY: all COM references are owned for the duration of each call.
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }?;
    let candidates = (0..)
        .map_while(|i| unsafe { factory.EnumAdapters1(i) }.ok())
        .filter_map(|adapter| {
            let desc = unsafe { adapter.GetDesc1() }.ok()?;
            if desc.VendorId != 0x10de || desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                return None;
            }
            let id = desc.AdapterLuid;
            let luid = (i64::from(id.HighPart) << 32) | i64::from(id.LowPart);
            Some(
                adapter
                    .cast::<IDXGIAdapter>()
                    .map_err(anyhow::Error::from)
                    .and_then(|a| create_on_adapter(Some(&a)).map(|_| luid)),
            )
        });
    verify_interop(candidates, crate::native_video::adapter_luid)
}

#[cfg(feature = "native-nvidia")]
fn verify_interop(
    devices: impl Iterator<Item = Result<i64>>,
    cuda_luid: impl FnOnce() -> Result<i64>,
) -> Result<()> {
    let mut last_error = None;
    let mut usable = devices.filter_map(|device| match device {
        Ok(luid) => Some(luid),
        Err(error) => {
            last_error = Some(error);
            None
        }
    });
    let Some(first) = usable.next() else {
        return Err(last_error.unwrap_or_else(|| anyhow!("no NVIDIA D3D11 adapter")));
    };
    let cuda = cuda_luid()?;
    ensure!(
        first == cuda || usable.any(|id| id == cuda),
        "CUDA adapter unavailable for D3D11"
    );
    Ok(())
}

/// Used by the isolated helper before probing CUDA or NVENC.
/// Don't override normal hybrid GPU selection if the default device works.
/// The returned LUID is local to this boot and must never be persisted.
#[cfg(feature = "native-nvidia")]
pub fn webview_fallback_adapter() -> Option<(i32, u32)> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter, IDXGIFactory1,
    };
    if create_on_adapter(None).is_ok() {
        return None;
    }
    // SAFETY: factory and enumerated COM references stay alive for each call.
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
    for index in 0.. {
        let candidate = unsafe { factory.EnumAdapters1(index) }.ok()?;
        let Ok(desc) = (unsafe { candidate.GetDesc1() }) else {
            continue;
        };
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
            continue;
        }
        let Ok(adapter) = candidate.cast::<IDXGIAdapter>() else {
            continue;
        };
        if create_on_adapter(Some(&adapter)).is_ok() {
            return Some((desc.AdapterLuid.HighPart, desc.AdapterLuid.LowPart));
        }
    }
    None
}

pub(super) fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    #[cfg(feature = "native-nvidia")]
    if let Ok(adapter) = cuda_adapter()
        && let Ok(device) = create_on_adapter(Some(&adapter))
    {
        return Ok(device);
    }
    create_on_adapter(None)
}

fn create_on_adapter(
    adapter: Option<&windows::Win32::Graphics::Dxgi::IDXGIAdapter>,
) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let levels = [
        D3D_FEATURE_LEVEL_11_1,
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    ];
    let mut device = None;
    let mut context = None;
    // SAFETY: standard hardware device creation with out-pointers to locals.
    unsafe {
        D3D11CreateDevice(
            adapter,
            if adapter.is_some() {
                windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN
            } else {
                D3D_DRIVER_TYPE_HARDWARE
            },
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .context("D3D11CreateDevice(hardware, BGRA)")?;
    let device: ID3D11Device = device.ok_or_else(|| anyhow!("no D3D11 device"))?;
    let context = context.ok_or_else(|| anyhow!("no D3D11 context"))?;
    let mt: ID3D11Multithread = context.cast().context("ID3D11Multithread")?;
    // SAFETY: valid interface; WGC uses the device from its own threads.
    let _ = unsafe { mt.SetMultithreadProtected(true) };
    Ok((device, context))
}

fn marker_x(i: u32, width: u32) -> u32 {
    (((MARKER_X0 + MARKER_DX * i) as u64 * width as u64) / REF_W as u64).min(width as u64 - 1)
        as u32
}

/// Returns `[x0, x1)` columns spanning all marker samples and the sample row `y`.
fn marker_span(width: u32, height: u32) -> (u32, u32, u32) {
    let x0 = marker_x(0, width);
    let x1 = marker_x(MARKER_CELLS as u32 - 1, width) + 1;
    let y = ((MARKER_Y as u64 * height as u64) / REF_H as u64).min(height as u64 - 1) as u32;
    (x0, x1, y)
}

/// Returns `[x0, x1)` columns spanning BOTH side-by-side tiles' marker cells on row `y`.
#[cfg(feature = "native-nvidia")]
fn dual_marker_span(tile_width: u32, height: u32) -> (u32, u32, u32) {
    let x0 = marker_x(0, tile_width);
    let x1 = tile_width + marker_x(MARKER_CELLS as u32 - 1, tile_width) + 1;
    let y = ((MARKER_Y as u64 * height as u64) / REF_H as u64).min(height as u64 - 1) as u32;
    (x0, x1, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "native-nvidia")]
    #[test]
    fn interop_skips_cuda_without_working_hardware_and_requires_the_exact_adapter() {
        let no_cuda = || panic!("unexpected CUDA initialization");
        assert!(verify_interop(std::iter::empty(), no_cuda).is_err());
        let failed = || Err(anyhow!("D3D unavailable"));
        let error = verify_interop([failed(), failed()].into_iter(), no_cuda).unwrap_err();
        assert_eq!(error.to_string(), "D3D unavailable");
        assert!(verify_interop([Ok(7), failed()].into_iter(), || Ok(9)).is_err());
        verify_interop([failed(), Ok(7), Ok(9)].into_iter(), || Ok(9)).unwrap();
        let first = std::iter::once(Ok(7)).chain(std::iter::from_fn(|| panic!("unused adapter")));
        verify_interop(first, || Ok(7)).unwrap();
    }

    #[test]
    fn marker_geometry_reference() {
        assert_eq!(marker_span(640, 360), (8, 505, 8));
        assert_eq!(marker_x(31, 1280), 1008);
        assert_eq!(marker_span(1920, 1080).2, 24);
    }

    #[cfg(feature = "native-nvidia")]
    #[test]
    fn dual_marker_span_covers_both_tiles_in_one_row() {
        assert_eq!(dual_marker_span(640, 360), (8, 1145, 8));
        for &(tw, th) in &[
            (320u32, 180u32),
            (640, 360),
            (960, 540),
            (1280, 720),
            (1920, 1080),
        ] {
            let (x0, x1, y) = dual_marker_span(tw, th);
            assert!(x0 < x1 && x1 <= tw * 2 && y < th);
            for i in 0..32u32 {
                let lx = marker_x(i, tw);
                let rx = tw + lx;
                assert!(lx >= x0 && lx < x1 && rx >= x0 && rx < x1);
            }
        }
    }
}
