//! Synthetic D3D11/DXGI Win32 window for Windows Graphics Capture.
//!
//! Each `GeneratedWindow` owns a dedicated per-monitor-DPI-aware GUI/render thread
//! that creates one borderless, non-activating `WS_POPUP` window of exact physical
//! client pixel dimensions (even when larger than the host monitor), binds a
//! flip-model DXGI swap chain preferring the adapter attached to that monitor,
//! presents an initial idle frame with an invalid marker, and then renders distinct
//! scheduled ticks on absolute wall-clock cadence via `Present(0)` while skipping
//! missed ticks without catch-up bursts.
//!
//! The `HWND` remains live and message-pumped from `new()` until `end()` or `Drop`,
//! including after the scheduled frame count completes, so capture consumers never
//! observe premature window destruction.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Serialize;
use windows::Win32::Foundation::{
    DXGI_STATUS_OCCLUDED, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HMODULE, HWND,
    LPARAM, LRESULT, RECT, S_OK, WPARAM,
};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_11_1, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BUFFER_DESC, D3D11_CPU_ACCESS_WRITE,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SDK_VERSION, D3D11_USAGE_DYNAMIC, D3D11_VIEWPORT, D3D11CreateDevice, ID3D11Buffer,
    ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader, ID3D11RenderTargetView, ID3D11Texture2D,
    ID3D11VertexShader,
};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND, DwmFlush, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_DEVICE_REMOVED,
    DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_INVALID_CALL, DXGI_ERROR_NOT_FOUND,
    DXGI_FEATURE_PRESENT_ALLOW_TEARING, DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT,
    DXGI_PRESENT_ALLOW_TEARING, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter1, IDXGIDevice1, IDXGIFactory2, IDXGIFactory5,
    IDXGISwapChain1,
};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_FLAGS, EnumDisplaySettingsExW,
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTOPRIMARY, MONITORINFOEXW, MonitorFromWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetWindowRect,
    HWND_BOTTOM, MA_NOACTIVATE, MINMAXINFO, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
    PM_REMOVE, PeekMessageW, PostMessageW, QS_ALLINPUT, RegisterClassExW, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SetWindowPos, TranslateMessage, WM_APP, WM_CLOSE, WM_DPICHANGED, WM_ERASEBKGND,
    WM_GETMINMAXINFO, WM_MOUSEACTIVATE, WNDCLASS_STYLES, WNDCLASSEXW, WS_CLIPCHILDREN,
    WS_CLIPSIBLINGS, WS_EX_NOACTIVATE, WS_EX_NOPARENTNOTIFY, WS_POPUP,
};
use windows::core::{BOOL, HRESULT, Interface, PCSTR, PCWSTR, s};
use windows_sys::Win32::Media::{TIMERR_NOERROR, timeBeginPeriod, timeEndPeriod};

/// Registered Win32 window class name shared by generated capture windows.
/// Capture consumers may verify both `GetCurrentProcessId()` and this class name.
#[allow(dead_code)]
pub(super) const WINDOW_CLASS_NAME: &str = "NoiseRelayGeneratedCaptureWindow";

const MARKER_BASE_WIDTH: u32 = 640;
const MARKER_BASE_HEIGHT: u32 = 360;
const MARKER_BASE_CELL: u32 = 16;
const MARKER_CELLS: u32 = 32;

/// High-contrast invalid 32-bit marker word rendered before `start()`.
/// Byte 0 (`0x55`) has Hamming distance 5–6 from valid tags `0xa1`/`0xa2`,
/// and byte 3 (`0x00`) mismatches the checksum `0x55 ^ 0xaa ^ 0x55 ^ 0x5a = 0xf0`.
const INVALID_MARKER_WORD: u32 = 0x55aa_5500;

const MIN_WIDTH: u32 = 64;
const MIN_HEIGHT: u32 = 36;
const MAX_DIMENSION: u32 = 16_384;
const MAX_FRAMES: u32 = 65_536;

/// Oversized clamp override for `WM_GETMINMAXINFO` so Win32 never clips windows
/// larger than the host monitor (e.g. 3840x2160 on a 1920x1080 display).
const MAX_TRACK_OVERRIDE: i32 = 32_768;

/// Flip-model swap-chain buffer count. Three buffers prevent `Present(0)` stalls
/// while DWM and WGC hold previous buffers during high-cadence rendering.
const SWAP_CHAIN_BUFFERS: u32 = 3;

/// Wake lead thresholds for `wait_until_due`: sleep via `MsgWaitForMultipleObjectsEx`
/// (with 1ms multimedia timer resolution active during playback), yield down to 300 us,
/// then finish the last few hundred microseconds cleanly without busy-spinning across the frame.
const SLEEP_WAKE_LEAD: Duration = Duration::from_millis(2);
const YIELD_WAKE_LEAD: Duration = Duration::from_micros(300);

/// Private window message posted by `start()` / `end()` to wake the GUI/render thread.
const WM_APP_WAKE: u32 = WM_APP + 1;

const SHADER_SOURCE: &str = include_str!("generated.hlsl");

static CLASS_REGISTERED: Mutex<bool> = Mutex::new(false);

/// Diagnostic snapshot of the generated window, adapter/display, and presentation trace.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Serialize)]
pub(super) struct GeneratedWindowDiagnostics {
    pub(super) track: u8,
    pub(super) class_name: String,
    pub(super) pid: u32,
    pub(super) requested_width: u32,
    pub(super) requested_height: u32,
    pub(super) client_width: u32,
    pub(super) client_height: u32,
    pub(super) window_rect: [i32; 4],
    pub(super) adapter_name: String,
    pub(super) adapter_vendor_id: u32,
    pub(super) adapter_device_id: u32,
    pub(super) adapter_luid: i64,
    pub(super) matched_monitor_adapter: bool,
    pub(super) display_name: Option<String>,
    pub(super) display_rect: Option<[i32; 4]>,
    pub(super) display_refresh_hz: Option<u32>,
    pub(super) swap_effect: &'static str,
    pub(super) allow_tearing_supported: bool,
    pub(super) used_tearing_present: bool,
    pub(super) scheduled_frames: u32,
    pub(super) presented_frames: u32,
    pub(super) skipped_frames: u32,
    pub(super) occluded_presents: u32,
    pub(super) failed_presents: u32,
    pub(super) first_presented_id: Option<u32>,
    pub(super) last_presented_id: Option<u32>,
    pub(super) render_p95_us: Option<u64>,
    pub(super) render_max_us: Option<u64>,
    pub(super) present_p50_us: Option<u64>,
    pub(super) present_p95_us: Option<u64>,
    pub(super) present_p99_us: Option<u64>,
    pub(super) present_max_us: Option<u64>,
    pub(super) last_error: Option<String>,
}

/// Scoped 1 ms Windows multimedia timer period acquired only during active playback.
pub(super) struct TimerPeriodGuard {
    active: bool,
}

impl TimerPeriodGuard {
    pub(super) fn acquire() -> Self {
        // SAFETY: paired with `timeEndPeriod(1)` in `Drop` when `TIMERR_NOERROR`.
        let active = unsafe { timeBeginPeriod(1) } == TIMERR_NOERROR;
        Self { active }
    }
}

impl Drop for TimerPeriodGuard {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: balances the successful `timeBeginPeriod(1)` call in `acquire`.
            unsafe {
                timeEndPeriod(1);
            }
        }
    }
}

/// Thread-safe ledger mapping each scheduled frame ID to the `Instant` taken
/// immediately before its successful (`S_OK`) `IDXGISwapChain1::Present(0, ...)`.
struct PresentLedger {
    slots: Box<[OnceLock<Instant>]>,
    in_flight: Mutex<Option<u32>>,
    in_flight_cv: Condvar,
}

impl PresentLedger {
    fn new(frames: u32) -> Self {
        let slots = (0..frames)
            .map(|_| OnceLock::new())
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            slots,
            in_flight: Mutex::new(None),
            in_flight_cv: Condvar::new(),
        }
    }

    fn begin_present(&self, id: u32) {
        let mut guard = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(id);
    }

    fn finish_present(&self, id: u32, before_present: Instant, succeeded: bool) {
        if succeeded && let Some(slot) = self.slots.get(id as usize) {
            let _ = slot.set(before_present);
        }
        let mut guard = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        *guard = None;
        self.in_flight_cv.notify_all();
    }

    fn get(&self, id: u32) -> Option<Instant> {
        let slot = self.slots.get(id as usize)?;
        if let Some(&ts) = slot.get() {
            return Some(ts);
        }
        // If a live capture consumer queries `id` in the microsecond window while
        // `Present` for `id` is still returning, wait for `Present` to confirm `S_OK`.
        let mut guard = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        while *guard == Some(id) {
            guard = self
                .in_flight_cv
                .wait(guard)
                .unwrap_or_else(|e| e.into_inner());
        }
        slot.get().copied()
    }
}

/// Absolute source schedule: which distinct picture ID is due at which offset.
/// `Fixed` is the historical `id * 1s / fps` cadence and keeps its exact arithmetic.
#[derive(Clone)]
pub(super) enum Schedule {
    Fixed {
        fps: u32,
        frames: u32,
    },
    /// Strictly increasing due offsets, one per distinct picture ID, ending at `end`.
    Offsets {
        due: Arc<[Duration]>,
        end: Duration,
    },
}

impl Schedule {
    pub(super) fn offsets(due: Vec<Duration>, end: Duration) -> Result<Self> {
        ensure!(
            (1..=MAX_FRAMES as usize).contains(&due.len()),
            "generated window schedule must hold 1..={MAX_FRAMES} pictures"
        );
        ensure!(
            due.windows(2).all(|w| w[0] < w[1]) && due.last().is_some_and(|&last| last < end),
            "generated window schedule must strictly increase before its end"
        );
        Ok(Self::Offsets {
            due: due.into(),
            end,
        })
    }

    pub(super) fn frames(&self) -> u32 {
        match self {
            Self::Fixed { frames, .. } => *frames,
            Self::Offsets { due, .. } => due.len() as u32,
        }
    }

    pub(super) fn due(&self, start: Instant, id: u32) -> Instant {
        match self {
            Self::Fixed { fps, .. } => tick_due(start, *fps, id),
            Self::Offsets { due, .. } => start + due[id as usize],
        }
    }

    fn resolve(&self, start: Instant, now: Instant, next_id: u32) -> Option<(u32, u32)> {
        match self {
            Self::Fixed { fps, frames } => {
                resolve_scheduled_tick(start, now, *fps, *frames, next_id)
            }
            Self::Offsets { due, end } => resolve_offset(due, *end, start, now, next_id),
        }
    }
}

struct StartCommand {
    start: Instant,
    schedule: Schedule,
    ledger: Arc<PresentLedger>,
}

#[derive(Default)]
struct ControlState {
    start_cmd: Option<StartCommand>,
    stop_requested: bool,
}

struct SharedState {
    control: Mutex<ControlState>,
    diagnostics: Mutex<GeneratedWindowDiagnostics>,
}

impl SharedState {
    fn stop_requested(&self) -> bool {
        self.control
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stop_requested
    }
}

struct InitInfo {
    hwnd_raw: usize,
    adapter_name: String,
    adapter_luid: i64,
    display_name: Option<String>,
}

/// Synthetic D3D11/DXGI Win32 window driven by its own GUI/render thread.
pub(super) struct GeneratedWindow {
    hwnd_raw: usize,
    adapter_name: String,
    adapter_luid: i64,
    display_name: Option<String>,
    shared: Arc<SharedState>,
    ledger: Option<Arc<PresentLedger>>,
    thread: Option<JoinHandle<Result<()>>>,
}

impl GeneratedWindow {
    /// Spawn the dedicated DPI-aware GUI/render thread, create the borderless
    /// non-activating `WS_POPUP` window at exact physical client pixel size
    /// `width × height`, initialize D3D11/DXGI, and present an initial idle frame
    /// carrying an invalid marker.
    pub(super) fn new(track: u8, width: u32, height: u32) -> Result<Self> {
        ensure!(
            matches!(track, 1 | 2),
            "generated window track must be 1 or 2, got {track}"
        );
        ensure!(
            (MIN_WIDTH..=MAX_DIMENSION).contains(&width)
                && (MIN_HEIGHT..=MAX_DIMENSION).contains(&height),
            "invalid generated window dimensions {width}x{height}"
        );

        let shared = Arc::new(SharedState {
            control: Mutex::new(ControlState::default()),
            diagnostics: Mutex::new(GeneratedWindowDiagnostics {
                track,
                class_name: WINDOW_CLASS_NAME.to_owned(),
                pid: unsafe { GetCurrentProcessId() },
                requested_width: width,
                requested_height: height,
                swap_effect: "FLIP_DISCARD",
                ..GeneratedWindowDiagnostics::default()
            }),
        });

        let (init_tx, init_rx) = mpsc::sync_channel::<Result<InitInfo>>(1);
        let thread_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name(format!("noise-gen-win-{track}"))
            .spawn(move || run_window_thread(track, width, height, thread_shared, init_tx))
            .context("spawning generated window GUI/render thread")?;

        match init_rx.recv() {
            Ok(Ok(info)) => Ok(Self {
                hwnd_raw: info.hwnd_raw,
                adapter_name: info.adapter_name,
                adapter_luid: info.adapter_luid,
                display_name: info.display_name,
                shared,
                ledger: None,
                thread: Some(handle),
            }),
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let join_err = match handle.join() {
                    Ok(Err(err)) => err,
                    Ok(Ok(())) => anyhow!("generated window thread exited before initialization"),
                    Err(_) => anyhow!("generated window thread panicked during initialization"),
                };
                Err(join_err)
            }
        }
    }

    /// Return the live `HWND` owned by this window. Valid until `end()` or `Drop`.
    pub(super) fn hwnd(&self) -> HWND {
        HWND(self.hwnd_raw as *mut c_void)
    }

    /// Begin rendering distinct scheduled ticks `0..frames` at `fps` starting at `start`.
    /// Missed ticks are skipped on absolute time without catch-up bursts.
    pub(super) fn start(&mut self, start: Instant, fps: u32, frames: u32) -> Result<()> {
        ensure!(fps > 0, "generated window fps must be positive");
        self.start_schedule(start, Schedule::Fixed { fps, frames })
    }

    /// Begin rendering distinct pictures `0..schedule.frames()` at their scheduled
    /// offsets. No Present occurs between scheduled pictures, so a held picture
    /// stays on screen without additional source submissions.
    pub(super) fn start_schedule(&mut self, start: Instant, schedule: Schedule) -> Result<()> {
        let frames = schedule.frames();
        ensure!(self.thread.is_some(), "generated window has already ended");
        ensure!(
            self.ledger.is_none(),
            "generated window has already started"
        );
        ensure!(
            (1..=MAX_FRAMES).contains(&frames),
            "generated window frames must be in 1..={MAX_FRAMES}, got {frames}"
        );

        let ledger = Arc::new(PresentLedger::new(frames));
        self.ledger = Some(Arc::clone(&ledger));
        {
            let mut diag = self
                .shared
                .diagnostics
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            diag.scheduled_frames = frames;
        }
        {
            let mut control = self
                .shared
                .control
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            ensure!(!control.stop_requested, "generated window is shutting down");
            control.start_cmd = Some(StartCommand {
                start,
                schedule,
                ledger,
            });
        }
        self.wake_gui_thread();
        Ok(())
    }

    /// Return the timestamp taken immediately before the successful (`S_OK`)
    /// `Present(0)` call for scheduled tick `id`, or `None` if not presented.
    pub(super) fn presented(&self, id: u32) -> Option<Instant> {
        self.ledger.as_ref()?.get(id)
    }

    /// Stop rendering, release D3D11/DXGI resources, destroy the `HWND`, and join
    /// the GUI/render thread. Idempotent; `presented()` and `diagnostics()` remain
    /// readable afterwards.
    pub(super) fn end(&mut self) -> Result<()> {
        let Some(handle) = self.thread.take() else {
            return Ok(());
        };
        {
            let mut control = self
                .shared
                .control
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            control.stop_requested = true;
        }
        self.wake_gui_thread();
        match handle.join() {
            Ok(result) => result,
            Err(_) => bail!("generated window GUI/render thread panicked"),
        }
    }

    fn wake_gui_thread(&self) {
        let hwnd = self.hwnd();
        if !hwnd.is_invalid() {
            // SAFETY: `PostMessageW` is thread-safe; posting `WM_APP_WAKE` immediately wakes
            // `MsgWaitForMultipleObjectsEx(..., QS_ALLINPUT, MWMO_INPUTAVAILABLE)`.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_WAKE, WPARAM(0), LPARAM(0));
            }
        }
    }

    #[allow(dead_code)]
    pub(super) fn class_name(&self) -> &'static str {
        WINDOW_CLASS_NAME
    }

    #[allow(dead_code)]
    pub(super) fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    #[allow(dead_code)]
    pub(super) fn adapter_luid(&self) -> i64 {
        self.adapter_luid
    }

    #[allow(dead_code)]
    pub(super) fn display_name(&self) -> Option<&str> {
        self.display_name.as_deref()
    }

    #[allow(dead_code)]
    pub(super) fn diagnostics(&self) -> GeneratedWindowDiagnostics {
        self.shared
            .diagnostics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Drop for GeneratedWindow {
    fn drop(&mut self) {
        let _ = self.end();
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FrameParams {
    width: u32,
    height: u32,
    marker_width: u32,
    marker_height: u32,
    track: u32,
    frame_id: u32,
    marker_word: u32,
    is_idle: u32,
}

struct MonitorDetails {
    hmonitor: HMONITOR,
    display_name: Option<String>,
    display_rect: Option<[i32; 4]>,
    display_refresh_hz: Option<u32>,
}

struct Renderer {
    _factory: IDXGIFactory2,
    _device: ID3D11Device,
    context: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain1,
    rtv: ID3D11RenderTargetView,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cbuffer: ID3D11Buffer,
    viewport: D3D11_VIEWPORT,
    track: u8,
    width: u32,
    height: u32,
    marker_width: u32,
    marker_height: u32,
    allow_tearing_supported: bool,
    use_tearing_present: bool,
    adapter_name: String,
    adapter_vendor_id: u32,
    adapter_device_id: u32,
    adapter_luid: i64,
    matched_monitor_adapter: bool,
}

impl Renderer {
    fn new(
        hwnd: HWND,
        track: u8,
        width: u32,
        height: u32,
        target_monitor: HMONITOR,
    ) -> Result<Self> {
        // SAFETY: creates a standard DXGI 1.2 factory.
        let factory: IDXGIFactory2 =
            unsafe { CreateDXGIFactory1() }.context("CreateDXGIFactory1")?;

        let (preferred_adapter, mut matched_monitor_adapter) =
            select_adapter_for_monitor(&factory, target_monitor);

        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut device = None;
        let mut context = None;

        let created = if let Some(adapter) = preferred_adapter.as_ref() {
            let base_adapter: windows::Win32::Graphics::Dxgi::IDXGIAdapter = adapter.cast()?;
            // SAFETY: non-null adapter requires `D3D_DRIVER_TYPE_UNKNOWN`.
            unsafe {
                D3D11CreateDevice(
                    &base_adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
            }
        } else {
            Err(windows::core::Error::empty())
        };

        if created.is_err() {
            matched_monitor_adapter = false;
            device = None;
            context = None;
            // SAFETY: default hardware adapter fallback when monitor adapter could not create D3D11.
            unsafe {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
            }
            .context("D3D11CreateDevice(hardware)")?;
        }

        let device = device.ok_or_else(|| anyhow!("D3D11CreateDevice returned no device"))?;
        let context = context.ok_or_else(|| anyhow!("D3D11CreateDevice returned no context"))?;

        let dxgi_device: IDXGIDevice1 = device.cast().context("ID3D11Device -> IDXGIDevice1")?;
        // Keep GPU queue depth minimal without blocking on vsync.
        // SAFETY: valid IDXGIDevice1.
        let _ = unsafe { dxgi_device.SetMaximumFrameLatency(1) };

        // Query the actual adapter description bound to the created device.
        // SAFETY: valid DXGI device and adapter.
        let adapter_desc = unsafe {
            let adapter = dxgi_device
                .GetAdapter()
                .context("IDXGIDevice::GetAdapter")?;
            let adapter1: IDXGIAdapter1 =
                adapter.cast().context("IDXGIAdapter -> IDXGIAdapter1")?;
            adapter1.GetDesc1().context("IDXGIAdapter1::GetDesc1")?
        };
        let adapter_name = utf16_z_to_string(&adapter_desc.Description);
        let adapter_luid = ((adapter_desc.AdapterLuid.HighPart as i64) << 32)
            | (adapter_desc.AdapterLuid.LowPart as i64);

        // Prevent Alt+Enter from ever switching the host display mode.
        // SAFETY: valid factory and HWND.
        unsafe { factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER) }
            .context("MakeWindowAssociation(DXGI_MWA_NO_ALT_ENTER)")?;

        let allow_tearing_supported = check_allow_tearing(&factory);
        let (swap_chain, use_tearing_present) = create_swap_chain(
            &factory,
            &device,
            hwnd,
            width,
            height,
            allow_tearing_supported,
        )?;

        // SAFETY: buffer 0 exists on a freshly created flip-model swap chain.
        let back_buffer: ID3D11Texture2D =
            unsafe { swap_chain.GetBuffer(0) }.context("IDXGISwapChain1::GetBuffer(0)")?;
        let mut rtv = None;
        // SAFETY: valid back buffer texture and output pointer.
        unsafe { device.CreateRenderTargetView(&back_buffer, None, Some(&mut rtv)) }
            .context("CreateRenderTargetView")?;
        let rtv = rtv.ok_or_else(|| anyhow!("CreateRenderTargetView returned no RTV"))?;

        let vs_blob = compile_shader("vs_main", s!("vs_main"), s!("vs_5_0"))?;
        let ps_blob = compile_shader("ps_main", s!("ps_main"), s!("ps_5_0"))?;

        let mut vs = None;
        // SAFETY: valid compiled vertex shader bytecode slice.
        unsafe {
            let bytecode = blob_bytes(&vs_blob);
            device.CreateVertexShader(bytecode, None, Some(&mut vs))
        }
        .context("CreateVertexShader")?;
        let vs = vs.ok_or_else(|| anyhow!("CreateVertexShader returned no shader"))?;

        let mut ps = None;
        // SAFETY: valid compiled pixel shader bytecode slice.
        unsafe {
            let bytecode = blob_bytes(&ps_blob);
            device.CreatePixelShader(bytecode, None, Some(&mut ps))
        }
        .context("CreatePixelShader")?;
        let ps = ps.ok_or_else(|| anyhow!("CreatePixelShader returned no shader"))?;

        let cbuffer_desc = D3D11_BUFFER_DESC {
            ByteWidth: size_of::<FrameParams>() as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut cbuffer = None;
        // SAFETY: valid constant buffer descriptor (32 bytes, 16-byte aligned).
        unsafe { device.CreateBuffer(&cbuffer_desc, None, Some(&mut cbuffer)) }
            .context("CreateBuffer(FrameParams)")?;
        let cbuffer = cbuffer.ok_or_else(|| anyhow!("CreateBuffer returned no constant buffer"))?;

        let (marker_width, marker_height) = marker_bounds(width, height);
        let viewport = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: width as f32,
            Height: height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };

        Ok(Self {
            _factory: factory,
            _device: device,
            context,
            swap_chain,
            rtv,
            vs,
            ps,
            cbuffer,
            viewport,
            track,
            width,
            height,
            marker_width,
            marker_height,
            allow_tearing_supported,
            use_tearing_present,
            adapter_name,
            adapter_vendor_id: adapter_desc.VendorId,
            adapter_device_id: adapter_desc.DeviceId,
            adapter_luid,
            matched_monitor_adapter,
        })
    }

    fn draw_frame(&self, frame_id: u32, is_idle: bool) -> Result<()> {
        let word = if is_idle {
            INVALID_MARKER_WORD
        } else {
            marker_word(self.track, frame_id as u16)
        };
        let params = FrameParams {
            width: self.width,
            height: self.height,
            marker_width: self.marker_width,
            marker_height: self.marker_height,
            track: u32::from(self.track),
            frame_id,
            marker_word: word,
            is_idle: u32::from(is_idle),
        };

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: dynamic constant buffer mapped on the owning immediate context.
        unsafe {
            self.context
                .Map(
                    &self.cbuffer,
                    0,
                    D3D11_MAP_WRITE_DISCARD,
                    0,
                    Some(&mut mapped),
                )
                .context("ID3D11DeviceContext::Map(FrameParams)")?;
            std::ptr::copy_nonoverlapping(
                (&params as *const FrameParams).cast::<u8>(),
                mapped.pData.cast::<u8>(),
                size_of::<FrameParams>(),
            );
            self.context.Unmap(&self.cbuffer, 0);

            // Flip-model Present unbinds the back-buffer RTV every frame, so rebind it here.
            self.context
                .OMSetRenderTargets(Some(&[Some(self.rtv.clone())]), None);
            self.context.RSSetViewports(Some(&[self.viewport]));
            self.context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.context.VSSetShader(&self.vs, None);
            self.context.PSSetShader(&self.ps, None);
            self.context
                .PSSetConstantBuffers(0, Some(&[Some(self.cbuffer.clone())]));
            self.context.Draw(3, 0);
        }
        Ok(())
    }

    fn present_flags(&self) -> DXGI_PRESENT {
        if self.use_tearing_present {
            DXGI_PRESENT_ALLOW_TEARING
        } else {
            DXGI_PRESENT(0)
        }
    }

    fn present_now(&mut self) -> (Instant, Instant, HRESULT) {
        let flags = self.present_flags();
        let before = Instant::now();
        // SAFETY: valid swap chain on the owning render thread.
        let mut hr = unsafe { self.swap_chain.Present(0, flags) };
        let mut after = Instant::now();
        // If tearing present is unexpectedly rejected at runtime, fall back once to Present(0, 0).
        if hr == DXGI_ERROR_INVALID_CALL && self.use_tearing_present {
            self.use_tearing_present = false;
            let retry_before = Instant::now();
            // SAFETY: valid swap chain retrying without tearing flag.
            hr = unsafe { self.swap_chain.Present(0, DXGI_PRESENT(0)) };
            after = Instant::now();
            return (retry_before, after, hr);
        }
        (before, after, hr)
    }

    fn clear_state(&self) {
        // SAFETY: unbinds pipeline resources on the owning thread before releasing COM objects.
        unsafe {
            self.context.ClearState();
            self.context.Flush();
        }
    }
}

struct WindowGuard {
    hwnd: HWND,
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

fn run_window_thread(
    track: u8,
    width: u32,
    height: u32,
    shared: Arc<SharedState>,
    init_tx: SyncSender<Result<InitInfo>>,
) -> Result<()> {
    // 1. Set per-monitor DPI awareness v2 on this creating thread before creating the HWND
    //    so physical client pixel dimensions are honored 1:1 without affecting host display.
    // SAFETY: thread-local DPI context call; safe before window creation.
    let _ = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };

    let setup = (|| -> Result<(WindowGuard, Renderer, InitInfo)> {
        let hwnd = create_generated_hwnd(track, width, height)?;
        let window_guard = WindowGuard { hwnd };

        let (client_w, client_h, window_rect) = query_window_geometry(hwnd)?;
        ensure!(
            client_w == width && client_h == height,
            "generated window client size {client_w}x{client_h} != requested {width}x{height}"
        );

        let monitor = query_monitor_details(hwnd);
        let mut renderer = Renderer::new(hwnd, track, width, height, monitor.hmonitor)?;

        // Warm up the pipeline and present an initial idle frame with an invalid marker.
        renderer.draw_frame(0, true)?;
        let (_, _, idle_hr) = renderer.present_now();
        if idle_hr.is_err() {
            bail!(
                "initial idle Present(0) failed with HRESULT 0x{:08x}",
                idle_hr.0 as u32
            );
        }
        pump_messages();
        // Best-effort DWM flush so DWMWA_EXTENDED_FRAME_BOUNDS and WGC item size are settled
        // immediately when `GeneratedWindow::new()` returns.
        // SAFETY: no arguments; flushes DWM composition queue.
        let _ = unsafe { DwmFlush() };
        pump_messages();

        let info = InitInfo {
            hwnd_raw: hwnd.0 as usize,
            adapter_name: renderer.adapter_name.clone(),
            adapter_luid: renderer.adapter_luid,
            display_name: monitor.display_name.clone(),
        };

        {
            let mut diag = shared.diagnostics.lock().unwrap_or_else(|e| e.into_inner());
            diag.client_width = client_w;
            diag.client_height = client_h;
            diag.window_rect = window_rect;
            diag.adapter_name = renderer.adapter_name.clone();
            diag.adapter_vendor_id = renderer.adapter_vendor_id;
            diag.adapter_device_id = renderer.adapter_device_id;
            diag.adapter_luid = renderer.adapter_luid;
            diag.matched_monitor_adapter = renderer.matched_monitor_adapter;
            diag.display_name = monitor.display_name;
            diag.display_rect = monitor.display_rect;
            diag.display_refresh_hz = monitor.display_refresh_hz;
            diag.allow_tearing_supported = renderer.allow_tearing_supported;
            diag.used_tearing_present = renderer.use_tearing_present;
        }

        Ok((window_guard, renderer, info))
    })();

    let (window_guard, mut renderer) = match setup {
        Ok((window_guard, renderer, info)) => {
            if init_tx.send(Ok(info)).is_err() {
                return Ok(());
            }
            (window_guard, renderer)
        }
        Err(err) => {
            let msg = format!("{err:#}");
            {
                let mut diag = shared.diagnostics.lock().unwrap_or_else(|e| e.into_inner());
                diag.last_error = Some(msg);
            }
            let _ = init_tx.send(Err(err));
            return Ok(());
        }
    };

    // 2. Wait while idle for `start()` or `end()`, pumping Win32 messages continuously.
    let start_cmd = loop {
        pump_messages();
        let next_action = {
            let mut control = shared.control.lock().unwrap_or_else(|e| e.into_inner());
            if control.stop_requested {
                None
            } else if let Some(cmd) = control.start_cmd.take() {
                Some(Some(cmd))
            } else {
                Some(None)
            }
        };
        match next_action {
            None => break None,
            Some(Some(cmd)) => break Some(cmd),
            Some(None) => {
                wait_for_message(100);
            }
        }
    };

    let mut render_durations_us = Vec::new();
    let mut present_durations_us = Vec::new();
    let mut presented_frames = 0u32;
    let mut skipped_frames = 0u32;
    let mut occluded_presents = 0u32;
    let mut failed_presents = 0u32;
    let mut first_presented_id = None;
    let mut last_presented_id = None;
    let mut fatal_error: Option<anyhow::Error> = None;

    // 3. Execute scheduled ticks on absolute time, skipping missed ticks (no bursts).
    if let Some(cmd) = start_cmd {
        let _timer_period = TimerPeriodGuard::acquire();
        let mut next_id = 0u32;
        let frames = cmd.schedule.frames();
        render_durations_us.reserve(frames as usize);
        present_durations_us.reserve(frames as usize);

        while next_id < frames && !shared.stop_requested() {
            pump_messages();
            let now = Instant::now();
            let Some((tick_id, skipped)) = cmd.schedule.resolve(cmd.start, now, next_id) else {
                skipped_frames += frames - next_id;
                break;
            };
            skipped_frames += skipped;

            let due = cmd.schedule.due(cmd.start, tick_id);
            if Instant::now() < due && !wait_until_due(due, &shared) {
                break;
            }

            // Re-check after waking in case OS scheduling delayed us past the next tick.
            let now_after = Instant::now();
            let Some((id, post_skipped)) = cmd.schedule.resolve(cmd.start, now_after, tick_id)
            else {
                skipped_frames += frames - tick_id;
                break;
            };
            skipped_frames += post_skipped;

            let draw_start = Instant::now();
            if let Err(err) = renderer.draw_frame(id, false) {
                failed_presents += 1;
                fatal_error = Some(err);
                break;
            }
            let draw_done = Instant::now();
            render_durations_us.push(draw_done.duration_since(draw_start).as_micros() as u64);

            cmd.ledger.begin_present(id);
            let (before_present, after_present, hr) = renderer.present_now();
            let succeeded = hr == S_OK;
            cmd.ledger.finish_present(id, before_present, succeeded);

            if succeeded {
                presented_frames += 1;
                first_presented_id.get_or_insert(id);
                last_presented_id = Some(id);
                present_durations_us
                    .push(after_present.duration_since(before_present).as_micros() as u64);
            } else if hr == DXGI_STATUS_OCCLUDED {
                occluded_presents += 1;
            } else {
                failed_presents += 1;
                let msg = format!(
                    "Present(0) failed for tick {id} with HRESULT 0x{:08x}",
                    hr.0 as u32
                );
                {
                    let mut diag = shared.diagnostics.lock().unwrap_or_else(|e| e.into_inner());
                    diag.last_error = Some(msg.clone());
                }
                if hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET {
                    fatal_error = Some(anyhow!(msg));
                    break;
                }
            }

            next_id = id + 1;
        }
    }

    // 4. Keep HWND alive and message-pumped until `end()` or `Drop` requests teardown.
    while !shared.stop_requested() {
        pump_messages();
        wait_for_message(100);
    }

    // 5. Finalize diagnostics, tear down D3D11/DXGI before destroying the HWND.
    render_durations_us.sort_unstable();
    present_durations_us.sort_unstable();
    {
        let mut diag = shared.diagnostics.lock().unwrap_or_else(|e| e.into_inner());
        diag.used_tearing_present = renderer.use_tearing_present;
        diag.presented_frames = presented_frames;
        diag.skipped_frames = skipped_frames;
        diag.occluded_presents = occluded_presents;
        diag.failed_presents = failed_presents;
        diag.first_presented_id = first_presented_id;
        diag.last_presented_id = last_presented_id;
        diag.render_p95_us = percentile_u64(&render_durations_us, 95);
        diag.render_max_us = render_durations_us.last().copied();
        diag.present_p50_us = percentile_u64(&present_durations_us, 50);
        diag.present_p95_us = percentile_u64(&present_durations_us, 95);
        diag.present_p99_us = percentile_u64(&present_durations_us, 99);
        diag.present_max_us = present_durations_us.last().copied();
        if let Some(ref err) = fatal_error {
            diag.last_error = Some(format!("{err:#}"));
        }
    }

    renderer.clear_state();
    drop(renderer);
    drop(window_guard);

    if let Some(err) = fatal_error {
        return Err(err);
    }
    Ok(())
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
    // SAFETY: valid WNDCLASSEXW with null-terminated UTF-16 class name.
    let atom = unsafe { RegisterClassExW(&wc) };
    if atom == 0 {
        // SAFETY: reads thread-local last Win32 error immediately after RegisterClassExW.
        let err = unsafe { GetLastError() };
        if err != ERROR_CLASS_ALREADY_EXISTS {
            bail!("RegisterClassExW failed with Win32 error {}", err.0);
        }
    }
    *registered = true;
    Ok(())
}

fn create_generated_hwnd(track: u8, width: u32, height: u32) -> Result<HWND> {
    // SAFETY: passing None returns the current executable module handle.
    let module = unsafe { GetModuleHandleW(None) }.context("GetModuleHandleW")?;
    let hinstance = HINSTANCE(module.0);
    ensure_window_class_registered(hinstance)?;

    let class_wide = to_wide_null(WINDOW_CLASS_NAME);
    let title_wide = to_wide_null(&format!("NoiseRelay Generated Track {track}"));

    // Borderless non-activating top-level WS_POPUP at (0, 0) on the primary monitor.
    // Placing at (0, 0) keeps physical and logical origins identical even across DPI contexts,
    // and WS_EX_NOACTIVATE prevents focus stealing and taskbar clutter without always-on-top.
    let ex_style = WS_EX_NOACTIVATE | WS_EX_NOPARENTNOTIFY;
    let style = WS_POPUP | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;

    // SAFETY: class is registered; WM_GETMINMAXINFO overrides max track size before sizing.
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
            None,
            None,
            Some(hinstance),
            None,
        )
    }
    .context("CreateWindowExW for generated capture window")?;

    // Disable DWM open/show transition animations and Windows 11 rounded corners so corner
    // pixel (0, 0) (marker cell 0) is never clipped or tinted.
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
    // SAFETY: valid HWND and attribute buffer; ignored gracefully on Windows 10.
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner_pref as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        )
    };

    // Show at the bottom of the non-topmost Z-order without activating or stealing focus,
    // forcing exact physical pixel dimensions even when larger than the monitor.
    // SAFETY: valid HWND created on this thread.
    unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_BOTTOM),
            0,
            0,
            width as i32,
            height as i32,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
    }
    .context("SetWindowPos(HWND_BOTTOM, SWP_NOACTIVATE | SWP_SHOWWINDOW)")?;
    pump_messages();
    Ok(hwnd)
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_GETMINMAXINFO => {
            // Allow windows larger than the host monitor (e.g. 4K on a 1080p display).
            // WM_GETMINMAXINFO arrives before WM_NCCREATE, so override unconditionally here.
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
        WM_CLOSE => LRESULT(0),
        WM_APP_WAKE => LRESULT(0),
        _ => {
            // SAFETY: standard default Win32 message dispatch.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

fn query_window_geometry(hwnd: HWND) -> Result<(u32, u32, [i32; 4])> {
    let mut client = RECT::default();
    // SAFETY: valid HWND and local RECT.
    unsafe { GetClientRect(hwnd, &mut client) }.context("GetClientRect")?;
    let mut wrect = RECT::default();
    // SAFETY: valid HWND and local RECT.
    unsafe { GetWindowRect(hwnd, &mut wrect) }.context("GetWindowRect")?;
    let cw = u32::try_from(client.right - client.left).context("negative client width")?;
    let ch = u32::try_from(client.bottom - client.top).context("negative client height")?;
    Ok((cw, ch, [wrect.left, wrect.top, wrect.right, wrect.bottom]))
}

fn query_monitor_details(hwnd: HWND) -> MonitorDetails {
    // SAFETY: valid HWND; falls back to primary monitor if needed.
    let hmonitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY) };
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: MONITORINFOEXW begins with MONITORINFO and cbSize is initialized.
    let ok =
        unsafe { GetMonitorInfoW(hmonitor, (&mut info as *mut MONITORINFOEXW).cast()) }.as_bool();
    if !ok {
        return MonitorDetails {
            hmonitor,
            display_name: None,
            display_rect: None,
            display_refresh_hz: None,
        };
    }

    let display_name = utf16_z_to_string(&info.szDevice);
    let rc = info.monitorInfo.rcMonitor;
    let display_rect = Some([rc.left, rc.top, rc.right, rc.bottom]);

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

    MonitorDetails {
        hmonitor,
        display_name: (!display_name.is_empty()).then_some(display_name),
        display_rect,
        display_refresh_hz: refresh,
    }
}

fn select_adapter_for_monitor(
    factory: &IDXGIFactory2,
    target_monitor: HMONITOR,
) -> (Option<IDXGIAdapter1>, bool) {
    let mut first_hw: Option<IDXGIAdapter1> = None;
    let mut adapter_idx = 0u32;
    loop {
        // SAFETY: standard DXGI adapter enumeration.
        let adapter = match unsafe { factory.EnumAdapters1(adapter_idx) } {
            Ok(a) => a,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(_) => break,
        };
        adapter_idx += 1;

        // SAFETY: valid adapter.
        let is_software = unsafe { adapter.GetDesc1() }
            .map(|d| (d.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0)
            .unwrap_or(false);
        if !is_software && first_hw.is_none() {
            first_hw = Some(adapter.clone());
        }

        if !target_monitor.is_invalid() {
            let mut output_idx = 0u32;
            loop {
                // SAFETY: standard DXGI output enumeration.
                let output = match unsafe { adapter.EnumOutputs(output_idx) } {
                    Ok(o) => o,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(_) => break,
                };
                output_idx += 1;
                // SAFETY: valid output.
                if let Ok(desc) = unsafe { output.GetDesc() }
                    && desc.Monitor == target_monitor
                {
                    return (Some(adapter), true);
                }
            }
        }
    }
    (first_hw, false)
}

fn check_allow_tearing(factory: &IDXGIFactory2) -> bool {
    let Ok(factory5) = factory.cast::<IDXGIFactory5>() else {
        return false;
    };
    let mut allow_tearing = BOOL(0);
    // SAFETY: queries DXGI_FEATURE_PRESENT_ALLOW_TEARING into a 4-byte BOOL.
    let ok = unsafe {
        factory5.CheckFeatureSupport(
            DXGI_FEATURE_PRESENT_ALLOW_TEARING,
            (&mut allow_tearing as *mut BOOL).cast(),
            size_of::<BOOL>() as u32,
        )
    }
    .is_ok();
    ok && allow_tearing.as_bool()
}

fn create_swap_chain(
    factory: &IDXGIFactory2,
    device: &ID3D11Device,
    hwnd: HWND,
    width: u32,
    height: u32,
    allow_tearing: bool,
) -> Result<(IDXGISwapChain1, bool)> {
    let make_desc = |flags: u32| DXGI_SWAP_CHAIN_DESC1 {
        Width: width,
        Height: height,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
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
        .context("CreateSwapChainForHwnd(FLIP_DISCARD)")?;
    Ok((sc, false))
}

fn compile_shader(label: &str, entry: PCSTR, target: PCSTR) -> Result<ID3DBlob> {
    compile_source(SHADER_SOURCE, s!("generated.hlsl"), label, entry, target)
}

pub(super) fn compile_source(
    source: &str,
    name: PCSTR,
    label: &str,
    entry: PCSTR,
    target: PCSTR,
) -> Result<ID3DBlob> {
    let mut code = None;
    let mut errors = None;
    // SAFETY: `SHADER_SOURCE` is valid UTF-8 HLSL with known length; entry/target are NUL-terminated.
    let res = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            name,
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
    // SAFETY: `ID3DBlob` guarantees `GetBufferPointer()` is valid for `GetBufferSize()` bytes.
    unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    }
}

fn pump_messages() {
    let mut msg = MSG::default();
    // SAFETY: drains queued messages for this thread's windows without blocking.
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn wait_for_message(timeout_ms: u32) {
    // SAFETY: waits for any queued Win32 message (including `WM_APP_WAKE`) or timeout.
    unsafe {
        let _ = MsgWaitForMultipleObjectsEx(None, timeout_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
    }
}

fn wait_until_due(due: Instant, shared: &SharedState) -> bool {
    loop {
        pump_messages();
        if shared.stop_requested() {
            return false;
        }
        let now = Instant::now();
        if now >= due {
            return true;
        }
        let remaining = due.duration_since(now);
        if remaining > SLEEP_WAKE_LEAD {
            let sleep_ms = ((remaining - SLEEP_WAKE_LEAD).as_millis() as u32).max(1);
            wait_for_message(sleep_ms);
        } else if remaining > YIELD_WAKE_LEAD {
            thread::yield_now();
        } else {
            std::hint::spin_loop();
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn utf16_z_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

#[inline]
fn marker_word(track: u8, id: u16) -> u32 {
    let [hi, lo] = id.to_be_bytes();
    let tag = 0xa0 | track;
    u32::from_be_bytes([tag, hi, lo, tag ^ hi ^ lo ^ 0x5a])
}

#[inline]
fn marker_bounds(width: u32, height: u32) -> (u32, u32) {
    let marker_width = ((MARKER_CELLS * MARKER_BASE_CELL) as u64 * u64::from(width)
        / u64::from(MARKER_BASE_WIDTH)) as u32;
    let marker_height = (u64::from(MARKER_BASE_CELL) * u64::from(height))
        .div_ceil(u64::from(MARKER_BASE_HEIGHT))
        .min(u64::from(height)) as u32;
    (marker_width, marker_height)
}

#[inline]
fn tick_due(start: Instant, fps: u32, id: u32) -> Instant {
    let nanos = (u128::from(id) * 1_000_000_000) / u128::from(fps);
    start + Duration::from_nanos(nanos as u64)
}

/// Resolve the next distinct tick to render on absolute wall-clock cadence.
/// Returns `Some((tick_id, skipped_count))` or `None` when the schedule is finished.
fn resolve_scheduled_tick(
    start: Instant,
    now: Instant,
    fps: u32,
    frames: u32,
    next_id: u32,
) -> Option<(u32, u32)> {
    if next_id >= frames {
        return None;
    }
    if now < start {
        return Some((next_id, 0));
    }
    let elapsed_ns = now.duration_since(start).as_nanos();
    let current_tick = (elapsed_ns * u128::from(fps)) / 1_000_000_000;
    if current_tick >= u128::from(frames) {
        return None;
    }
    let current_tick = current_tick as u32;
    if current_tick > next_id {
        Some((current_tick, current_tick - next_id))
    } else {
        Some((next_id, 0))
    }
}

/// `resolve_scheduled_tick` for an explicit offset list: the newest picture whose
/// due offset has passed, never earlier than `next_id`; `None` once `end` passes.
fn resolve_offset(
    due: &[Duration],
    end: Duration,
    start: Instant,
    now: Instant,
    next_id: u32,
) -> Option<(u32, u32)> {
    if next_id as usize >= due.len() {
        return None;
    }
    if now < start {
        return Some((next_id, 0));
    }
    let elapsed = now.duration_since(start);
    if elapsed >= end {
        return None;
    }
    let current = due.partition_point(|&offset| offset <= elapsed) as u32;
    let current = current.saturating_sub(1);
    if current > next_id {
        Some((current, current - next_id))
    } else {
        Some((next_id, 0))
    }
}

fn percentile_u64(sorted: &[u64], pct: usize) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    let idx = (sorted.len() * pct).div_ceil(100).saturating_sub(1);
    sorted.get(idx).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hlsl_marker_cell(px: u32, width: u32) -> u32 {
        (((px + 1) * 40 - 1) / width).min(31)
    }

    #[test]
    fn marker_word_round_trips_and_idle_is_invalid() {
        for track in [1u8, 2u8] {
            for id in [0u16, 1, 42, 255, 256, 1024, u16::MAX] {
                let word = marker_word(track, id);
                let mut samples = [0u8; 32];
                for (i, sample) in samples.iter_mut().enumerate() {
                    *sample = if (word >> (31 - i)) & 1 != 0 { 255 } else { 0 };
                }
                assert_eq!(
                    super::super::checked_marker(&samples),
                    Some((track, u32::from(id)))
                );
            }
        }

        let mut idle_samples = [0u8; 32];
        for (i, sample) in idle_samples.iter_mut().enumerate() {
            *sample = if (INVALID_MARKER_WORD >> (31 - i)) & 1 != 0 {
                255
            } else {
                0
            };
        }
        assert_eq!(super::super::checked_marker(&idle_samples), None);
    }

    #[test]
    fn marker_cells_align_with_pool_sample_points() {
        for &(w, h) in &[
            (320u32, 180u32),
            (322, 182),
            (640, 360),
            (1280, 720),
            (1366, 768),
            (1920, 1080),
            (2560, 1440),
            (3840, 2160),
        ] {
            let (mw, mh) = marker_bounds(w, h);
            let sample_y = ((8u64 * u64::from(h)) / 360).min(u64::from(h) - 1) as u32;
            assert!(sample_y < mh, "sample_y {sample_y} >= mh {mh} for {w}x{h}");
            for cell in 0..32u32 {
                let sample_x =
                    (((8 + 16 * cell) as u64 * u64::from(w)) / 640).min(u64::from(w) - 1) as u32;
                assert!(
                    sample_x < mw,
                    "sample_x {sample_x} >= mw {mw} for cell {cell} at width {w}"
                );
                assert_eq!(
                    hlsl_marker_cell(sample_x, w),
                    cell,
                    "mismatch at width {w} cell {cell}"
                );
            }
        }
    }

    #[test]
    fn schedule_skips_missed_ticks_without_bursting() {
        let start = Instant::now();
        // Before start -> tick 0, no skip.
        assert_eq!(
            resolve_scheduled_tick(start + Duration::from_millis(50), start, 60, 10, 0),
            Some((0, 0))
        );
        // Right at tick 0 -> tick 0.
        assert_eq!(
            resolve_scheduled_tick(start, start, 60, 10, 0),
            Some((0, 0))
        );
        // Finished tick 0 quickly -> next is tick 1 with no skip.
        assert_eq!(
            resolve_scheduled_tick(start, start + Duration::from_millis(2), 60, 10, 1),
            Some((1, 0))
        );
        // Stalled across ticks 1 and 2 (at 55ms -> tick 3 at 60fps) -> skip ticks 1 & 2, jump to 3.
        assert_eq!(
            resolve_scheduled_tick(start, start + Duration::from_millis(55), 60, 10, 1),
            Some((3, 2))
        );
        // Past the final tick -> None (finished).
        assert_eq!(
            resolve_scheduled_tick(start, start + Duration::from_secs(1), 60, 10, 4),
            None
        );
    }

    #[test]
    fn offset_schedule_skips_missed_pictures_and_holds_between_them() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let due = [ms(0), ms(10), ms(20), ms(400)];
        let resolve = |at: u64, next| resolve_offset(&due, ms(500), start, start + ms(at), next);
        assert_eq!(resolve(0, 0), Some((0, 0)));
        // Before picture 1 is due the next picture is still 1.
        assert_eq!(resolve(5, 1), Some((1, 0)));
        // Late across picture 1: render 2, skip 1.
        assert_eq!(resolve(25, 1), Some((2, 1)));
        // During the hold nothing newer is due; the next picture waits for 400 ms.
        assert_eq!(resolve(250, 3), Some((3, 0)));
        assert_eq!(resolve(500, 3), None);
        assert_eq!(resolve(0, 4), None);
        assert!(Schedule::offsets(vec![ms(1), ms(1)], ms(5)).is_err());
        assert!(Schedule::offsets(vec![ms(1)], ms(1)).is_err());
        let fixed = Schedule::Fixed {
            fps: 120,
            frames: 10,
        };
        assert_eq!(fixed.due(start, 3), tick_due(start, 120, 3));
    }

    #[test]
    fn hlsl_shaders_compile_with_d3dcompile() {
        let vs = compile_shader("vs_main", s!("vs_main"), s!("vs_5_0")).expect("vs_main compiles");
        let ps = compile_shader("ps_main", s!("ps_main"), s!("ps_5_0")).expect("ps_main compiles");
        assert!(!blob_bytes(&vs).is_empty());
        assert!(!blob_bytes(&ps).is_empty());
    }
}
