//! Opt-in DXGI presentation sink for two full-resolution decoded SDR NVDEC streams,
//! composited side-by-side in a single generated non-activating Win32 window.
//!
//! # Architecture & Tap Lifetimes
//! - `PresentationSink::open` spawns one dedicated per-monitor-DPI-aware GUI/render
//!   thread that exclusively owns the `HWND`, D3D11 device/context (matched to CUDA
//!   device 0's LUID), DXGI `FLIP_DISCARD` swap chain, per-slot D3D11 `R8`/`R8G8`
//!   textures, and CUDA-D3D11 `CUgraphicsResource` registrations.
//! - Each slot (`Slot::Left`, `Slot::Right`) owns a reference-counted `Arc<SlotShared>`
//!   containing a bounded 3-buffer CUDA device-memory NV12 pool and its own retained
//!   CUDA `Primary` context handle.
//! - Inside `Decoder`'s NVDEC display callback (`State::observe`), `SurfaceTap::submit_yuv420`
//!   copies the mapped full-resolution NV12 surface into a free CUDA staging buffer on
//!   the decoder's `CUstream` and calls `cuStreamSynchronize` **before** returning, so
//!   `cuvidUnmapVideoFrame64` never runs with an in-flight copy.
//! - Dropping `PresentationSink` before `Decoder` (or vice versa) in any order is safe:
//!   `PresentationSink` marks `closed = true`, unregisters CUDA-D3D11 resources before
//!   releasing D3D11 textures/device, destroys the `HWND`, and joins its thread; any
//!   lingering `SurfaceTap` sees `closed == true`, counts `dropped_after_close`, and
//!   returns `Ok(())`. CUDA staging buffers are freed by `SlotShared::drop` only after
//!   both the presentation thread and `SurfaceTap` have dropped, while `SlotShared`'s
//!   own retained `Primary` context is still valid.
//! - On every render cycle, the presentation thread renders both tiles into the final
//!   swap-chain backbuffer, reads back the single marker row across both tiles directly
//!   from that rendered backbuffer (proving completed GPU rendering and actual pixel
//!   identity independent of metadata), then times immediately around `Present`.

mod d3d;
mod pacer;

use std::cmp::Ordering;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail, ensure};
use mini_cuda::{CUDA_MEMCPY2D_st, CUdeviceptr, CUmemorytype, CUstream};
use serde::Serialize;
use windows::Win32::Foundation::{DXGI_STATUS_OCCLUDED, HWND, S_OK};
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET};
use windows::Win32::System::Threading::GetCurrentProcessId;

use super::super::cuda::{self, Primary};
use crate::window_capture::timer::WaitableTimer;
use d3d::{PresenterD3D, PresenterMetadata, WINDOW_CLASS_NAME, WindowGuard};
use pacer::{MAX_PACE_BUFFER_MS, MAX_PACED_SLOT_BUFFERS, PollDecision, SlotPacer};

pub(super) const MARKER_CELLS: usize = 32;
const MARKER_BASE_WIDTH: u32 = 640;
const MARKER_BASE_HEIGHT: u32 = 360;
const MARKER_BASE_CELL: u32 = 16;
const MARKER_X0: u32 = 8;
const MARKER_DX: u32 = 16;
const MARKER_Y: u32 = 8;

/// High-contrast invalid 32-bit marker word painted onto idle tiles before any
/// decoded frame arrives. Byte 0 (`0x55`) fails the `0xa1`/`0xa2` tag check and
/// byte 3 (`0x00`) fails the checksum check.
pub(super) const INVALID_MARKER_WORD: u32 = 0x55aa_5500;

/// Maximum per-slot CUDA staging buffers: 1 in `latest_ready`, 1 checked out by
/// the presentation thread for interop upload, 1 free for the decoder thread.
const MAX_SLOT_BUFFERS: usize = 3;

const MIN_TILE_WIDTH: u32 = 320;
const MIN_TILE_HEIGHT: u32 = 180;
const MAX_TILE_WIDTH: u32 = 4096;
const MAX_TILE_HEIGHT: u32 = 2160;

/// Tile position in the side-by-side presentation window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Slot {
    Left = 0,
    Right = 1,
}

impl Slot {
    fn index(self) -> usize {
        self as usize
    }

    fn name(self) -> &'static str {
        match self {
            Slot::Left => "left",
            Slot::Right => "right",
        }
    }
}

/// Input and output transfer functions for both tiles of one viewer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[repr(u32)]
pub enum PresentationColor {
    #[default]
    Sdr709 = 0,
    Pq2020 = 1,
    PqToSdr709 = 2,
}

impl PresentationColor {
    fn bytes_per_sample(self) -> usize {
        if self == Self::Sdr709 { 1 } else { 2 }
    }
}

/// Configuration for the opt-in dual-track SDR DXGI presentation fixture.
#[derive(Clone, Copy, Debug)]
pub struct PresentationConfig {
    pub color: PresentationColor,
    /// Physical pixel dimensions `(width, height)` of ONE tile. The window client
    /// size is `(tile_size.0 * 2, tile_size.1)`. Defaults to `(640, 360)`.
    pub tile_size: (u32, u32),
    /// Expected checked marker scene tag (`1` or `2`) for `[Left, Right]`.
    pub expected_scenes: [u8; 2],
    /// Wire track IDs for reporting `[Left, Right]`.
    pub tracks: [u8; 2],
    /// `false` (default): `Present(0)` (with `DXGI_PRESENT_ALLOW_TEARING` when supported)
    /// for low-latency presentation; `true`: `Present(1, 0)`.
    pub vsync: bool,
    /// Maximum time after one tile arrives to wait for the other active decoder.
    pub pair_window_ms: u32,
    /// Target per-tile paced presentation cushion in milliseconds (`0` = disabled,
    /// `1..=16` = bounded per-tile RTP/arrival pacing; mutually exclusive with
    /// `pair_window_ms > 0`).
    pub pace_buffer_ms: u32,
}

impl Default for PresentationConfig {
    fn default() -> Self {
        Self {
            tile_size: (640, 360),
            color: PresentationColor::Sdr709,
            expected_scenes: [1, 2],
            tracks: [1, 2],
            vsync: false,
            pair_window_ms: 0,
            pace_buffer_ms: 0,
        }
    }
}

impl PresentationConfig {
    fn validate(self) -> Result<()> {
        ensure!(
            self.pair_window_ms <= 4,
            "tile pairing must fit within four milliseconds"
        );
        ensure!(
            self.pace_buffer_ms <= MAX_PACE_BUFFER_MS,
            "paced presentation buffer must be at most {MAX_PACE_BUFFER_MS} milliseconds"
        );
        ensure!(
            self.pace_buffer_ms == 0 || self.pair_window_ms == 0,
            "paced presentation and tile pairing window cannot both be enabled"
        );
        let (tw, th) = self.tile_size;
        ensure!(
            (MIN_TILE_WIDTH..=MAX_TILE_WIDTH).contains(&tw)
                && (MIN_TILE_HEIGHT..=MAX_TILE_HEIGHT).contains(&th)
                && tw.is_multiple_of(2)
                && th.is_multiple_of(2),
            "invalid presentation tile dimensions {tw}x{th}"
        );
        ensure!(
            self.expected_scenes.iter().all(|&s| matches!(s, 1 | 2)),
            "expected presentation scenes must be 1 or 2, got {:?}",
            self.expected_scenes
        );
        Ok(())
    }
}

/// One verified, monotonically advancing frame ID read directly from the final
/// rendered swap-chain backbuffer and submitted via a successful (`S_OK`) `Present`.
#[derive(Clone, Copy, Debug)]
pub struct PresentEvent {
    /// Final backbuffer RGB at the six HDR reference patch centres.
    pub patch_rgb: Option<[[u16; 3]; 6]>,
    /// Checked 16-bit marker ID recovered from the rendered backbuffer pixels.
    pub marker_id: u16,
    /// NVDEC container timestamp (e.g. RTP timestamp) attached to the latched frame.
    pub decoder_timestamp: i64,
    /// Host `Instant` when `SurfaceTap::submit_yuv420` finished copying the NVDEC frame.
    pub decoded_at: Instant,
    /// Host `Instant` immediately BEFORE the successful `Present` call.
    pub present_start: Instant,
    /// Host `Instant` immediately AFTER the successful `Present` returned `S_OK`.
    pub present_return: Instant,
    /// `true` if both tiles simultaneously displayed valid matching-track markers.
    pub both_tracks_valid: bool,
    /// `true` if the opposite tile also advanced with a fresh valid marker on this Present.
    pub peer_also_fresh: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct TimingStats {
    pub count: usize,
    pub p50_us: Option<u64>,
    pub p95_us: Option<u64>,
    pub p99_us: Option<u64>,
    pub max_us: Option<u64>,
}

impl TimingStats {
    fn from_values(mut values: Vec<u64>) -> Self {
        if values.is_empty() {
            return Self::default();
        }
        values.sort_unstable();
        let at = |pct: usize| {
            let idx = (values.len() * pct).div_ceil(100).saturating_sub(1);
            values.get(idx).copied()
        };
        Self {
            count: values.len(),
            p50_us: at(50),
            p95_us: at(95),
            p99_us: at(99),
            max_us: values.last().copied(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct SlotReport {
    pub slot: &'static str,
    pub track: u8,
    pub expected_scene: u8,
    pub coded_size: Option<(u32, u32)>,
    /// Total full-resolution NV12 frames copied from NVDEC into this slot's CUDA pool.
    pub submitted_from_decoder: u64,
    /// Frames overwritten or evicted in the slot before the presenter latched them
    /// (includes paced queue-overflow and live-catchup drops).
    pub dropped_before_present: u64,
    /// Paced-mode frames evicted because the bounded per-slot queue or staging pool was full.
    pub paced_queue_drops: u64,
    /// Paced-mode frames skipped by live catchup when overdue backlog accumulated.
    pub paced_catchup_drops: u64,
    /// Number of per-tile paced clock resets triggered by RTP/arrival gaps or discontinuities.
    pub paced_clock_resets: u64,
    /// Number of paced frames clamped by the per-frame hold ceiling.
    pub paced_hold_clamps: u64,
    /// Peak queued depth observed in paced mode for this slot.
    pub max_paced_queue_depth: usize,
    /// Frames offered to the tap after the sink closed.
    pub dropped_after_close: u64,
    /// Frames still queued in the slot that could not be presented before teardown.
    pub unpresented_pending_at_close: u64,
    /// Latched updates submitted by a successful (`S_OK`) `Present`.
    pub presented_updates: u64,
    /// Return time of the last successful present containing a new picture on this tile.
    #[serde(skip)]
    pub last_update_at: Option<Instant>,
    /// Latched updates whose `Present` returned `DXGI_STATUS_OCCLUDED`.
    pub occluded_updates: u64,
    /// Latched updates whose `Present` returned an error HRESULT.
    pub failed_updates: u64,
    /// Distinct monotonically advancing verified pixel IDs read back from the final backbuffer.
    pub distinct_presented_ids: u64,
    /// Updated presents whose rendered backbuffer marker could not be decoded.
    pub invalid_markers: u64,
    /// Updated presents whose rendered backbuffer marker carried the wrong scene tag.
    pub wrong_track_markers: u64,
    /// Updated presents whose rendered backbuffer marker repeated the previous ID.
    pub duplicate_ids_on_update: u64,
    /// Updated presents whose rendered backbuffer marker went backward / out of order.
    pub out_of_order_ids: u64,
    /// Successful presents where this slot was NOT updated (displaying its previous frame).
    pub stale_on_present: u64,
    /// Successful presents where this slot had not yet received any decoded frame.
    pub missing_on_present: u64,
    /// Successful presents where an un-updated tile's backbuffer marker unexpectedly corrupted.
    pub stale_marker_corruptions: u64,
    pub first_presented_id: Option<u16>,
    pub last_presented_id: Option<u16>,
    /// Latency from decoder tap completion (`decoded_at`) to `present_start`.
    pub decode_to_present_start: TimingStats,
    /// Latency from decoder tap completion (`decoded_at`) to `present_return`.
    pub decode_to_present_return: TimingStats,
    /// Longest gap between consecutive advancing verified presents on this slot.
    pub max_present_gap_us: u64,
    /// Per-frame verified present events for caller-side `local_clock` / source correlation.
    #[serde(skip)]
    pub events: Vec<PresentEvent>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct PresentationReport {
    pub color: PresentationColor,
    pub pair_window_ms: u32,
    pub pace_buffer_ms: u32,
    pub class_name: String,
    pub pid: u32,
    pub window_size: (u32, u32),
    pub tile_size: (u32, u32),
    pub adapter_name: String,
    pub adapter_luid: i64,
    pub matched_cuda_adapter: bool,
    pub display_name: Option<String>,
    pub display_refresh_hz: Option<u32>,
    pub swap_effect: &'static str,
    pub vsync: bool,
    pub allow_tearing_supported: bool,
    pub used_tearing_present: bool,
    /// Total `Present` calls attempted for decoded frames (excluding the initial idle frame).
    pub present_attempts: u64,
    /// Successful (`S_OK`) `Present` calls.
    pub successful_presents: u64,
    /// `DXGI_STATUS_OCCLUDED` `Present` calls (not counted as successful).
    pub occluded_presents: u64,
    /// Error-HRESULT `Present` calls.
    pub failed_presents: u64,
    /// Successful presents where BOTH tiles updated and advanced with valid matching markers.
    pub both_tracks_fresh_presents: u64,
    /// Successful presents where exactly ONE tile advanced while the other was stale or missing.
    pub one_track_stale_presents: u64,
    /// Successful presents where NEITHER tile advanced (duplicate/out-of-order/invalid).
    pub both_tracks_stale_presents: u64,
    /// Successful presents where BOTH tiles simultaneously showed valid matching-track markers.
    pub both_tracks_valid_presents: u64,
    /// Max observed circular `u16` difference between left and right valid marker IDs on a Present.
    pub max_inter_track_id_skew: Option<u16>,
    /// CUDA staging -> D3D11 Y/UV interop upload duration per present cycle.
    pub interop_upload: TimingStats,
    /// D3D11 tile composite + final-backbuffer marker row readback duration per present cycle.
    pub render_and_marker_readback: TimingStats,
    /// Duration of successful `Present` calls (`present_return - present_start`).
    pub present_call: TimingStats,
    pub slots: [SlotReport; 2],
    pub last_error: Option<String>,
}

/// Thread-safe wrapper around the process-wide CUDA primary context refcount.
struct SharedPrimary(Primary);

// SAFETY: A CUDA primary context handle is thread-safe to push/pop on any worker
// thread (`cuCtxPushCurrent` / `cuCtxPopCurrent`) and release once in `Drop`.
unsafe impl Send for SharedPrimary {}
// SAFETY: Shared references only call thread-safe CUDA Driver API context stack operations.
unsafe impl Sync for SharedPrimary {}

struct CudaNv12Buffer {
    ptr: CUdeviceptr,
    pitch: usize,
    coded: (u32, u32),
}

struct ReadyFrame {
    buf: CudaNv12Buffer,
    timestamp: i64,
    decoded_at: Instant,
}

struct SlotBufferState {
    coded: Option<(u32, u32)>,
    max_buffers: usize,
    allocated: usize,
    free: Vec<CudaNv12Buffer>,
    pacer: SlotPacer<CudaNv12Buffer>,
    submitted_from_decoder: u64,
    dropped_before_present: u64,
    dropped_after_close: u64,
    source_closed: bool,
}

impl SlotBufferState {
    fn new(pace_buffer_ms: u32) -> Self {
        let max_buffers = if pace_buffer_ms > 0 {
            MAX_PACED_SLOT_BUFFERS
        } else {
            MAX_SLOT_BUFFERS
        };
        Self {
            coded: None,
            max_buffers,
            allocated: 0,
            free: Vec::with_capacity(max_buffers),
            pacer: SlotPacer::new(pace_buffer_ms),
            submitted_from_decoder: 0,
            dropped_before_present: 0,
            dropped_after_close: 0,
            source_closed: false,
        }
    }
}

struct SlotShared {
    primary: SharedPrimary,
    state: Mutex<SlotBufferState>,
}

impl SlotShared {
    fn new(pace_buffer_ms: u32) -> Result<Self> {
        Ok(Self {
            primary: SharedPrimary(Primary::retain()?),
            state: Mutex::new(SlotBufferState::new(pace_buffer_ms)),
        })
    }

    fn return_buffer(&self, buf: CudaNv12Buffer) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.free.push(buf);
    }

    fn take_latest(&self) -> Option<ReadyFrame> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.pacer.pop_immediate().map(|frame| ReadyFrame {
            buf: frame.payload,
            timestamp: frame.timestamp,
            decoded_at: frame.decoded_at,
        })
    }

    fn poll_due(&self, now: Instant) -> PollDecision<ReadyFrame> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let SlotBufferState {
            free,
            pacer,
            dropped_before_present,
            ..
        } = &mut *guard;
        match pacer.poll_due(now, |old_buf| {
            free.push(old_buf);
            *dropped_before_present += 1;
        }) {
            PollDecision::Empty => PollDecision::Empty,
            PollDecision::WaitUntil(deadline) => PollDecision::WaitUntil(deadline),
            PollDecision::Ready(frame) => PollDecision::Ready(ReadyFrame {
                buf: frame.payload,
                timestamp: frame.timestamp,
                decoded_at: frame.decoded_at,
            }),
        }
    }

    fn note_presented(&self, presented_at: Instant) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.pacer.note_presented(presented_at);
    }
}

impl Drop for SlotShared {
    fn drop(&mut self) {
        let guard = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        let has_buffers = !guard.free.is_empty() || !guard.pacer.is_empty();
        if !has_buffers {
            return;
        }
        let Ok(_current) = self.primary.0.enter() else {
            return;
        };
        // SAFETY: `SlotShared::drop` runs only after both the presentation thread and
        // `SurfaceTap` have dropped, so no GPU stream can still reference these buffers.
        unsafe {
            for buf in guard.free.drain(..) {
                if buf.ptr != 0 {
                    let _ = (self.primary.0.api.cuMemFree_v2)(buf.ptr);
                }
            }
            for buf in guard.pacer.drain_all() {
                if buf.ptr != 0 {
                    let _ = (self.primary.0.api.cuMemFree_v2)(buf.ptr);
                }
            }
        }
    }
}

/// Ensures a checked-out CUDA staging buffer is always returned to its slot pool,
/// even if an interop copy or D3D call fails mid-way.
struct BufferCheckout<'a> {
    slot: &'a SlotShared,
    buf: Option<CudaNv12Buffer>,
}

impl<'a> BufferCheckout<'a> {
    fn new(slot: &'a SlotShared, buf: CudaNv12Buffer) -> Self {
        Self {
            slot,
            buf: Some(buf),
        }
    }

    fn as_ref(&self) -> &CudaNv12Buffer {
        self.buf.as_ref().expect("buffer checked out")
    }
}

impl Drop for BufferCheckout<'_> {
    fn drop(&mut self) {
        if let Some(buf) = self.buf.take() {
            self.slot.return_buffer(buf);
        }
    }
}

struct SinkShared {
    slots: [Arc<SlotShared>; 2],
    closed: AtomicBool,
    drain_on_stop: AtomicBool,
    hwnd_raw: AtomicUsize,
    presented: [Arc<AtomicUsize>; 2],
    occluded: Arc<AtomicBool>,
}

impl SinkShared {
    fn wake(&self) {
        let raw = self.hwnd_raw.load(AtomicOrdering::Acquire);
        if raw != 0 {
            d3d::post_wake(HWND(raw as *mut c_void));
        }
    }
}

/// Single-owner decoder tap handle handed to `Device::open_presented` /
/// `Decoder::new_presented`. Moves safely onto the decoder's `spawn_blocking` thread.
pub struct SurfaceTap {
    pub(super) embedded: bool,
    pub(super) readback: bool,
    pub(super) color: PresentationColor,
    slot_idx: usize,
    slot: Arc<SlotShared>,
    sink: Arc<SinkShared>,
}

impl SurfaceTap {
    pub fn color(&self) -> PresentationColor {
        self.color
    }

    /// Copy a mapped full-resolution NV12 CUDA surface into this slot's private CUDA
    /// staging pool on `stream` and synchronize `stream` BEFORE returning, so the
    /// caller may immediately call `cuvidUnmapVideoFrame64`.
    ///
    /// Requires the CUDA primary context to be current on the calling thread.
    pub(super) fn submit_yuv420(
        &mut self,
        stream: CUstream,
        src_ptr: CUdeviceptr,
        src_pitch: u32,
        coded_w: u32,
        coded_h: u32,
        timestamp: i64,
    ) -> Result<()> {
        if self.sink.closed.load(AtomicOrdering::Acquire) {
            let mut guard = self.slot.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.dropped_after_close += 1;
            return Ok(());
        }

        let coded = (coded_w, coded_h);
        ensure!(
            (src_pitch as usize) >= coded_w as usize * self.color.bytes_per_sample(),
            "invalid NVDEC presentation row pitch"
        );
        let buf = self.acquire_buffer(coded)?;
        let total_rows = coded_h as usize + (coded_h / 2) as usize;
        let copy = CUDA_MEMCPY2D_st {
            srcXInBytes: 0,
            srcY: 0,
            srcMemoryType: CUmemorytype::CU_MEMORYTYPE_DEVICE,
            srcHost: ptr::null(),
            srcDevice: src_ptr,
            srcArray: ptr::null_mut(),
            srcPitch: src_pitch as usize,
            dstXInBytes: 0,
            dstY: 0,
            dstMemoryType: CUmemorytype::CU_MEMORYTYPE_DEVICE,
            dstHost: ptr::null_mut(),
            dstDevice: buf.ptr,
            dstArray: ptr::null_mut(),
            dstPitch: buf.pitch,
            WidthInBytes: coded_w as usize * self.color.bytes_per_sample(),
            Height: total_rows,
        };

        let api = self.slot.primary.0.api;
        // SAFETY: decoder holds the CUDA primary context current and `src_ptr` mapped.
        // We always synchronize `stream` before returning so `cuvidUnmapVideoFrame64`
        // never observes an in-flight copy.
        let copy_res = unsafe {
            let launched = cuda::check(
                (api.cuMemcpy2DAsync_v2)(&copy, stream),
                "cuMemcpy2DAsync_v2(NVDEC -> presentation staging)",
            );
            let synced = cuda::check(
                (api.cuStreamSynchronize)(stream),
                "cuStreamSynchronize(NVDEC -> presentation staging)",
            );
            launched.and(synced)
        };
        if let Err(err) = copy_res {
            self.slot.return_buffer(buf);
            return Err(err);
        }

        let decoded_at = Instant::now();
        let should_wake = {
            let mut guard = self.slot.state.lock().unwrap_or_else(|e| e.into_inner());
            if self.sink.closed.load(AtomicOrdering::Acquire) {
                guard.free.push(buf);
                guard.dropped_after_close += 1;
                false
            } else {
                guard.submitted_from_decoder += 1;
                let SlotBufferState {
                    free,
                    pacer,
                    dropped_before_present,
                    ..
                } = &mut *guard;
                pacer.push(buf, timestamp, decoded_at, |old_buf| {
                    free.push(old_buf);
                    *dropped_before_present += 1;
                });
                true
            }
        };
        if should_wake {
            self.sink.wake();
        }
        Ok(())
    }

    fn acquire_buffer(&mut self, coded: (u32, u32)) -> Result<CudaNv12Buffer> {
        let api = self.slot.primary.0.api;
        let reuse = {
            let mut guard = self.slot.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.coded = Some(coded);
            if let Some(buf) = guard.free.pop() {
                Some(buf)
            } else if guard.allocated < guard.max_buffers {
                guard.allocated += 1;
                None
            } else if let Some(old) = guard.pacer.reclaim_oldest() {
                guard.dropped_before_present += 1;
                Some(old)
            } else {
                anyhow::bail!("presentation slot {} staging pool exhausted", self.slot_idx);
            }
        };
        if let Some(buf) = reuse {
            if buf.coded == coded {
                return Ok(buf);
            }
            // Only retire a buffer once checked out exclusively. The presenter
            // may still own another buffer from before this resize. Replace it
            // lazily on its next checkout, without growing the bounded pool.
            // SAFETY: the decoder thread holds the matching CUDA context.
            cuda::check(unsafe { (api.cuMemFree_v2)(buf.ptr) }, "cuMemFree(resized staging)")?;
        }
        let mut ptr: CUdeviceptr = 0;
        let mut pitch: usize = 0;
        let total_rows = coded.1 as usize + (coded.1 / 2) as usize;
        // SAFETY: decoder thread holds CUDA primary context current.
        let alloc = cuda::check(
            unsafe {
                (api.cuMemAllocPitch)(
                    &mut ptr,
                    &mut pitch,
                    coded.0 as usize * self.color.bytes_per_sample(),
                    total_rows,
                    16,
                )
            },
            "cuMemAllocPitch(presentation NV12 staging)",
        );
        if let Err(err) = alloc {
            let mut guard = self.slot.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.allocated = guard.allocated.saturating_sub(1);
            return Err(err);
        }
        Ok(CudaNv12Buffer { ptr, pitch, coded })
    }
}

impl Drop for SurfaceTap {
    fn drop(&mut self) {
        let mut guard = self.slot.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.source_closed = true;
        drop(guard);
        self.sink.wake();
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct PresentationStartup {
    pub slot_cuda_context_us: u64,
    pub create_window_us: u64,
    pub select_adapter_us: u64,
    pub create_d3d_device_us: u64,
    pub configure_swap_chain_us: u64,
    pub compile_shaders_us: u64,
    pub create_pipeline_us: u64,
    pub first_idle_present_us: u64,
}

/// Starts the viewer's D3D device without selecting a track or opening a window.
/// Move this handle into the first presentation sink to reuse that device.
pub struct PresentationDevice(JoinHandle<Result<d3d::GraphicsDevice>>);

impl PresentationDevice {
    pub fn prepare() -> Result<Self> {
        thread::Builder::new()
            .name("noise-d3d-device".into())
            .spawn(d3d::GraphicsDevice::create)
            .map(Self)
            .context("starting D3D device preparation")
    }

    /// Check the graphics path as well as NVDEC before advertising playback.
    /// No swap chain or window is created during the probe.
    pub fn check_available() -> Result<()> {
        Self::prepare()?.take().map(drop)
    }

    fn take(self) -> Result<d3d::GraphicsDevice> {
        self.0
            .join()
            .map_err(|_| anyhow!("D3D device preparation panicked"))?
    }

    #[cfg(test)]
    fn failed_for_test(message: &'static str) -> Self {
        Self(thread::spawn(move || Err(anyhow!("{message}"))))
    }
}

/// Opt-in side-by-side DXGI presentation window for two full-resolution SDR NVDEC streams.
pub struct PresentationSink {
    pub startup: PresentationStartup,
    config: PresentationConfig,
    buffer_size: (u32, u32),
    tile_size: (u32, u32),
    hwnd_raw: usize,
    shared: Arc<SinkShared>,
    taps: [Option<SurfaceTap>; 2],
    thread: Option<JoinHandle<Result<PresentationReport>>>,
    stopped: tokio::sync::watch::Receiver<()>,
}

#[derive(Clone, Copy)]
enum PresentationWindow {
    Fixture,
    Playback,
    Embedded { panel: usize, tiles: u32 },
}

impl PresentationWindow {
    fn tiles(self) -> u32 {
        match self {
            Self::Embedded { tiles, .. } => tiles,
            _ => 2,
        }
    }

    fn buffer_size(self, tile: (u32, u32), panel: Option<(i32, i32)>) -> (u32, u32) {
        if let Some((width, height)) = panel {
            return (width.clamp(64, 3840) as u32, height.clamp(64, 2160) as u32);
        }
        (tile.0 * self.tiles(), tile.1)
    }

    fn panel(self) -> Option<HWND> {
        match self {
            Self::Embedded { panel, .. } => Some(HWND(panel as *mut c_void)),
            _ => None,
        }
    }
}

impl PresentationSink {
    /// Whether Windows already has a 10-bit PQ output enabled on the decoder's adapter.
    pub fn active_hdr_output_available() -> Result<bool> {
        d3d::active_hdr_output_available()
    }
    /// Spawn the dedicated DPI-aware GUI/render thread, create the non-activating
    /// borderless `WS_POPUP` window on the CUDA-matched NVIDIA adapter, and present
    /// an initial idle frame with invalid markers.
    pub fn open(config: PresentationConfig) -> Result<Self> {
        Self::open_prepared(config, PresentationDevice::prepare()?)
    }

    /// Present ordinary video. Completed frames stay on the GPU, inactive tiles are
    /// cleared, and memory use is independent of the duration of the call.
    pub fn open_playback(
        config: PresentationConfig,
        inputs: [crate::client::publish::VideoColor; 2],
    ) -> Result<Self> {
        Self::playback(config, inputs, PresentationWindow::Playback)
    }

    /// Present into the Windows client's marked voice-room panel. A single
    /// publication gets the full surface; two publications share it side by side.
    pub fn open_embedded_playback(
        config: PresentationConfig,
        inputs: [crate::client::publish::VideoColor; 2],
        panel: usize,
        tiles: u32,
    ) -> Result<Self> {
        ensure!(
            panel != 0 && (1..=2).contains(&tiles),
            "invalid playback panel or tile count"
        );
        Self::playback(
            config,
            inputs,
            PresentationWindow::Embedded { panel, tiles },
        )
    }
    fn playback(
        config: PresentationConfig,
        inputs: [crate::client::publish::VideoColor; 2],
        window: PresentationWindow,
    ) -> Result<Self> {
        let colors = inputs.map(|input| match input {
            crate::client::publish::VideoColor::Hdr
                if config.color == PresentationColor::Pq2020 =>
            {
                PresentationColor::Pq2020
            }
            crate::client::publish::VideoColor::Hdr => PresentationColor::PqToSdr709,
            _ => PresentationColor::Sdr709,
        });
        Self::start(config, PresentationDevice::prepare()?, window, colors)
    }
    pub fn open_prepared(config: PresentationConfig, device: PresentationDevice) -> Result<Self> {
        Self::start(
            config,
            device,
            PresentationWindow::Fixture,
            [config.color; 2],
        )
    }
    fn start(
        config: PresentationConfig,
        device: PresentationDevice,
        window: PresentationWindow,
        colors: [PresentationColor; 2],
    ) -> Result<Self> {
        config.validate()?;
        // Wait for hardware D3D11 device creation inside the render thread
        // before creating any Win32 window or retaining CUDA primary contexts,
        // so a D3D11 failure (e.g. 0x8007000E) returns cleanly without racing
        // into `cuDevicePrimaryCtxRetain`.
        let (init_tx, init_rx) = mpsc::sync_channel(1);
        let (thread_alive, stopped) = tokio::sync::watch::channel(());
        let handle = thread::Builder::new()
            .name("noise-dxgi-present".to_owned())
            .spawn(move || {
                let _alive = thread_alive;
                run_presentation_thread(config, device, init_tx, window, colors)
            })
            .context("spawning DXGI presentation thread")?;

        match init_rx.recv() {
            Ok(Ok(ready)) => Ok(Self {
                startup: ready.startup,
                config,
                buffer_size: ready.buffer_size,
                tile_size: (ready.buffer_size.0 / window.tiles(), ready.buffer_size.1),
                hwnd_raw: ready.hwnd_raw,
                shared: ready.shared,
                taps: ready.taps,
                thread: Some(handle),
                stopped,
            }),
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let err = match handle.join() {
                    Ok(Err(err)) => err,
                    Ok(Ok(_)) => anyhow!("presentation thread exited before initialization"),
                    Err(_) => anyhow!("presentation thread panicked during initialization"),
                };
                Err(err)
            }
        }
    }

    /// A counter of updates accepted by DXGI. Reading it never holds up a
    /// decoder or keeps the presentation device alive after teardown.
    pub fn presentation_count(&self, slot: Slot) -> impl Fn() -> usize + Send + 'static {
        let count = self.shared.presented[slot.index()].clone();
        move || count.load(AtomicOrdering::Relaxed)
    }

    /// A hidden or covered swap chain can legitimately stop presenting.
    pub fn presentation_occluded(&self) -> impl Fn() -> bool + Send + 'static {
        let occluded = self.shared.occluded.clone();
        move || occluded.load(AtomicOrdering::Relaxed)
    }

    /// Take the single-owner `SurfaceTap` for `Slot::Left` or `Slot::Right`.
    pub fn take_tap(&mut self, slot: Slot) -> Result<SurfaceTap> {
        self.taps[slot.index()]
            .take()
            .with_context(|| format!("presentation tap for {:?} slot was already taken", slot))
    }

    /// Completes if the window closes or the presentation device fails. Call
    /// finish afterwards for the final result and any device error.
    pub async fn stopped(&self) {
        let _ = self.stopped.clone().changed().await;
    }

    /// Live `HWND` of the generated presentation window (valid until `finish()` / `Drop`).
    pub fn hwnd(&self) -> HWND {
        HWND(self.hwnd_raw as *mut c_void)
    }

    /// Win32 window class name (`"NoiseRelayDecodedPresentationWindow"`).
    pub fn class_name(&self) -> &'static str {
        WINDOW_CLASS_NAME
    }

    /// Presentation configuration used to create this sink window.
    pub fn config(&self) -> PresentationConfig {
        self.config
    }

    /// Initial backbuffer dimensions of the left tile, in pixels.
    pub fn tile_size(&self) -> (u32, u32) {
        self.tile_size
    }

    /// Initial backbuffer size in pixels.
    pub fn window_size(&self) -> (u32, u32) {
        self.buffer_size
    }

    /// Expected checked marker scene IDs `[Left, Right]`.
    pub fn expected_scenes(&self) -> [u8; 2] {
        self.config.expected_scenes
    }

    /// Reported wire track IDs `[Left, Right]`.
    pub fn tracks(&self) -> [u8; 2] {
        self.config.tracks
    }

    /// Drain any already-submitted pending frames, tear down CUDA-D3D11 interop and
    /// D3D11/DXGI resources, destroy the `HWND`, join the presentation thread, and
    /// return the final `PresentationReport`.
    pub fn finish(mut self) -> Result<PresentationReport> {
        let Some(handle) = self.thread.take() else {
            bail!("presentation sink already finished");
        };
        self.shared
            .drain_on_stop
            .store(true, AtomicOrdering::Release);
        self.shared.closed.store(true, AtomicOrdering::Release);
        self.shared.wake();
        match handle.join() {
            Ok(result) => result,
            Err(_) => bail!("DXGI presentation thread panicked"),
        }
    }
}

impl Drop for PresentationSink {
    fn drop(&mut self) {
        let Some(handle) = self.thread.take() else {
            return;
        };
        self.shared
            .drain_on_stop
            .store(false, AtomicOrdering::Release);
        self.shared.closed.store(true, AtomicOrdering::Release);
        self.shared.wake();
        let _ = handle.join();
    }
}

/// What the presentation thread reports once its window is up.
struct PresentationReady {
    hwnd_raw: usize,
    startup: PresentationStartup,
    buffer_size: (u32, u32),
    shared: Arc<SinkShared>,
    taps: [Option<SurfaceTap>; 2],
}

type PresentationInit = Result<PresentationReady>;

struct ThreadSetup {
    window_guard: WindowGuard,
    presenter: PresenterD3D,
    meta: PresenterMetadata,
    shared: Arc<SinkShared>,
    taps: [Option<SurfaceTap>; 2],
}

fn format_device_error(err: anyhow::Error, removed_reason: Option<u32>) -> anyhow::Error {
    match removed_reason {
        Some(code) => err.context(format!(
            "D3D11 presentation device removed (GetDeviceRemovedReason=0x{code:08x})"
        )),
        None => err,
    }
}

fn run_presentation_thread(
    config: PresentationConfig,
    device: PresentationDevice,
    init_tx: mpsc::SyncSender<PresentationInit>,
    window: PresentationWindow,
    colors: [PresentationColor; 2],
) -> Result<PresentationReport> {
    d3d::set_thread_dpi_aware();
    let readback = matches!(window, PresentationWindow::Fixture);
    let mut buffer_size = window.buffer_size(config.tile_size, None);
    let mut previous_panel_size = None;

    let mut startup = PresentationStartup::default();
    let setup = (|| -> Result<ThreadSetup> {
        let prepared = d3d::PreparedDevice::prepare(device, &mut startup)?;
        let start = Instant::now();
        let window_guard =
            d3d::create_presentation_hwnd(buffer_size.0, buffer_size.1, !readback, window.panel())?;
        let hwnd = window_guard.hwnd;
        if let Some(panel) = window.panel() {
            d3d::fit_to_panel(hwnd, panel, &mut previous_panel_size)?;
        }
        buffer_size = window.buffer_size(config.tile_size, previous_panel_size);
        startup.create_window_us = start.elapsed().as_micros() as u64;
        let mut presenter = PresenterD3D::new(
            hwnd,
            config,
            buffer_size,
            window,
            colors,
            prepared,
            &mut startup,
        )?;

        let slot_start = Instant::now();
        let left = Arc::new(SlotShared::new(config.pace_buffer_ms)?);
        let right = Arc::new(SlotShared::new(config.pace_buffer_ms)?);
        startup.slot_cuda_context_us = slot_start.elapsed().as_micros() as u64;
        let shared = Arc::new(SinkShared {
            slots: [Arc::clone(&left), Arc::clone(&right)],
            closed: AtomicBool::new(false),
            drain_on_stop: AtomicBool::new(false),
            hwnd_raw: AtomicUsize::new(hwnd.0 as usize),
            occluded: Arc::default(),
            presented: std::array::from_fn(|_| Arc::new(AtomicUsize::new(0))),
        });
        let taps = [
            Some(SurfaceTap {
                embedded: window.panel().is_some(),
                readback,
                color: colors[0],
                slot_idx: 0,
                slot: left,
                sink: Arc::clone(&shared),
            }),
            Some(SurfaceTap {
                embedded: window.panel().is_some(),
                readback,
                color: colors[1],
                slot_idx: 1,
                slot: right,
                sink: Arc::clone(&shared),
            }),
        ];

        let start = Instant::now();

        // Warm up the pipeline with an initial idle frame carrying invalid markers.
        if readback {
            let initial = presenter
                .render_and_read_backbuffer_markers()
                .map_err(|err| format_device_error(err, presenter.device_removed_reason()))?;
            let [left_idle, right_idle] = initial.markers;
            ensure!(
                decode_checked_marker(&left_idle).is_none()
                    && decode_checked_marker(&right_idle).is_none(),
                "initial idle backbuffer unexpectedly decoded as a valid marker"
            );
        } else {
            presenter
                .draw_tiles([false; 2], false, previous_panel_size)
                .map_err(|err| format_device_error(err, presenter.device_removed_reason()))?;
        }
        let (_, _, idle_hr) = presenter.present_now();
        if idle_hr.is_err() {
            return Err(format_device_error(
                anyhow!(
                    "initial idle presentation Present failed with HRESULT 0x{:08x}",
                    idle_hr.0 as u32
                ),
                presenter.device_removed_reason(),
            ));
        }
        d3d::pump_messages();
        d3d::flush_dwm_best_effort();
        d3d::pump_messages();

        startup.first_idle_present_us = start.elapsed().as_micros() as u64;
        let meta = presenter.metadata();
        Ok(ThreadSetup {
            window_guard,
            presenter,
            meta,
            shared,
            taps,
        })
    })();

    let (window_guard, mut presenter, meta, shared) = match setup {
        Ok(ThreadSetup {
            window_guard,
            presenter,
            meta,
            shared,
            taps,
        }) => {
            let hwnd_raw = window_guard.hwnd.0 as usize;
            if init_tx
                .send(Ok(PresentationReady {
                    hwnd_raw,
                    startup,
                    buffer_size,
                    shared: Arc::clone(&shared),
                    taps,
                }))
                .is_err()
            {
                shared.hwnd_raw.store(0, AtomicOrdering::Release);
                drop(presenter);
                drop(window_guard);
                return Ok(PresentationReport::default());
            }
            (window_guard, presenter, meta, shared)
        }
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return Ok(PresentationReport::default());
        }
    };

    let mut accountant = PresentationAccountant::new(config, buffer_size, &meta);
    accountant.tile_size = (buffer_size.0 / window.tiles(), buffer_size.1);
    let mut fatal_error: Option<anyhow::Error> = None;
    let wait_timer = (config.pace_buffer_ms > 0)
        .then(WaitableTimer::create)
        .flatten();

    let mut visible = [true; 2];
    loop {
        d3d::pump_messages();
        let old_panel_size = previous_panel_size;
        if let Some(panel) = window.panel()
            && let Err(error) =
                d3d::fit_to_panel(window_guard.hwnd, panel, &mut previous_panel_size)
        {
            fatal_error = Some(error);
            break;
        }
        if old_panel_size != previous_panel_size {
            let buffer_size = window.buffer_size(config.tile_size, previous_panel_size);
            if let Err(error) = presenter.resize_embedded(buffer_size) {
                fatal_error = Some(format_device_error(
                    error,
                    presenter.device_removed_reason(),
                ));
                break;
            }
            accountant.window_size = buffer_size;
            accountant.tile_size = (buffer_size.0 / window.tiles(), buffer_size.1);
        }
        let closed = shared.closed.load(AtomicOrdering::Acquire);
        if !readback && d3d::CLOSE_REQUESTED.get() {
            shared.closed.store(true, AtomicOrdering::Release);
            break;
        }
        let drain_on_stop = shared.drain_on_stop.load(AtomicOrdering::Acquire);
        if closed && !drain_on_stop {
            break;
        }

        let previous_visible = visible;
        if !readback {
            visible = shared.slots.each_ref().map(|slot| {
                !slot
                    .state
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .source_closed
            });
        }
        let needs_redraw = visible != previous_visible || old_panel_size != previous_panel_size;
        let ready = if config.pace_buffer_ms > 0 {
            if closed && drain_on_stop {
                let drained = shared.slots.each_ref().map(|slot| slot.take_latest());
                if drained.iter().all(Option::is_none) {
                    break;
                }
                drained
            } else {
                let now = Instant::now();
                let mut polled: [Option<ReadyFrame>; 2] = [None, None];
                let mut next_deadline: Option<Instant> = None;
                for (idx, slot) in shared.slots.iter().enumerate() {
                    match slot.poll_due(now) {
                        PollDecision::Empty => {}
                        PollDecision::Ready(frame) => polled[idx] = Some(frame),
                        PollDecision::WaitUntil(deadline) => {
                            next_deadline = Some(match next_deadline {
                                Some(prev) => prev.min(deadline),
                                None => deadline,
                            });
                        }
                    }
                }
                if !needs_redraw && polled.iter().all(Option::is_none) {
                    if let Some(deadline) = next_deadline {
                        let wait = deadline.saturating_duration_since(Instant::now());
                        if !wait.is_zero() {
                            if let Some(timer) = &wait_timer {
                                timer.wait_for_message_or_duration(wait);
                            } else {
                                let ms = wait.as_millis().clamp(1, u128::from(u32::MAX - 1)) as u32;
                                d3d::wait_for_message(ms);
                            }
                        }
                    } else if shared.closed.load(AtomicOrdering::Acquire) {
                        break;
                    } else {
                        d3d::wait_for_message(50);
                    }
                    continue;
                }
                polled
            }
        } else {
            let mut polled = shared.slots.each_ref().map(|slot| slot.take_latest());
            if !needs_redraw && polled.iter().all(Option::is_none) {
                if shared.closed.load(AtomicOrdering::Acquire) {
                    break;
                }
                d3d::wait_for_message(50);
                continue;
            }
            if config.pair_window_ms > 0
                && polled.iter().any(Option::is_some)
                && let Some(missing) = polled.iter().position(Option::is_none)
            {
                let live = 1 - missing;
                let until = polled[live].as_ref().expect("one tile is ready").decoded_at
                    + std::time::Duration::from_millis(u64::from(config.pair_window_ms));
                while !shared.closed.load(AtomicOrdering::Acquire) && Instant::now() < until {
                    {
                        let peer = shared.slots[missing]
                            .state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if peer.source_closed || peer.submitted_from_decoder == 0 {
                            break;
                        }
                    }
                    polled[missing] = shared.slots[missing].take_latest();
                    if polled[missing].is_some()
                        || !shared.slots[live]
                            .state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .pacer
                            .is_empty()
                    {
                        break;
                    }
                    d3d::wait_for_message(1);
                    d3d::pump_messages();
                }
                if polled[missing].is_none() {
                    polled[missing] = shared.slots[missing].take_latest();
                }
            }
            polled
        };

        // Keep checkouts in scope until CUDA -> D3D11 interop copy completes, then return
        // both staging buffers immediately so decoders never wait on D3D rendering/Present.
        let upload_start = Instant::now();
        let mut updates: [Option<SlotUpdateMeta>; 2] = [None, None];
        let mut upload_err: Option<anyhow::Error> = None;

        for (idx, ready_opt) in ready.into_iter().enumerate() {
            let Some(ready) = ready_opt else { continue };
            let checkout = BufferCheckout::new(&shared.slots[idx], ready.buf);
            if !readback && !visible[idx] {
                // This frame was queued before the source ended. Its tile is now blank.
                shared.slots[idx]
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .dropped_before_present += 1;
                continue;
            }
            let buf = checkout.as_ref();
            if let Err(err) = presenter.upload_slot(idx, buf.coded, buf.ptr, buf.pitch) {
                upload_err = Some(err);
                break;
            }
            updates[idx] = Some(SlotUpdateMeta {
                patch_rgb: None,
                decoder_timestamp: ready.timestamp,
                decoded_at: ready.decoded_at,
            });
            drop(checkout);
        }

        if let Some(err) = upload_err {
            fatal_error = Some(format_device_error(err, presenter.device_removed_reason()));
            break;
        }
        let upload_us = upload_start.elapsed().as_micros() as u64;

        let render_start = Instant::now();
        let markers = if readback {
            let rendered = match presenter.render_and_read_backbuffer_markers() {
                Ok(samples) => samples,
                Err(err) => {
                    fatal_error = Some(format_device_error(err, presenter.device_removed_reason()));
                    break;
                }
            };
            if let Some(patches) = rendered.patches {
                for (update, patch) in updates.iter_mut().zip(patches) {
                    if let Some(update) = update {
                        update.patch_rgb = Some(patch);
                    }
                }
            }
            Some(rendered.markers)
        } else {
            if let Err(err) = presenter.draw_tiles(visible, false, previous_panel_size) {
                fatal_error = Some(format_device_error(err, presenter.device_removed_reason()));
                break;
            }
            None
        };
        let render_readback_us = render_start.elapsed().as_micros() as u64;

        let (present_start, present_return, hr) = presenter.present_now();
        let outcome = if hr == S_OK {
            PresentOutcome::Success
        } else if hr == DXGI_STATUS_OCCLUDED {
            PresentOutcome::Occluded
        } else {
            PresentOutcome::Failed(hr.0 as u32)
        };

        shared.occluded.store(outcome == PresentOutcome::Occluded, AtomicOrdering::Relaxed);
        if outcome == PresentOutcome::Success {
            for (idx, upd) in updates.iter().enumerate() {
                if upd.is_some() {
                    shared.presented[idx].fetch_add(1, AtomicOrdering::Relaxed);
                    if config.pace_buffer_ms > 0 {
                        shared.slots[idx].note_presented(present_return);
                    }
                }
            }
        }

        if let Some([left, right]) = markers {
            accountant.record_present(
                updates,
                [decode_checked_marker(&left), decode_checked_marker(&right)],
                outcome,
                upload_us,
                render_readback_us,
                present_start,
                present_return,
            );
        } else {
            accountant.present_attempts += 1;
            match outcome {
                PresentOutcome::Success => {
                    accountant.successful_presents += 1;
                    for (update, slot) in updates.iter().zip(&mut accountant.slots) {
                        if update.is_some() {
                            slot.presented_updates += 1;
                            slot.last_present_at = Some(present_return);
                        }
                    }
                }
                PresentOutcome::Occluded => {
                    accountant.occluded_presents += 1;
                    for (update, slot) in updates.iter().zip(&mut accountant.slots) {
                        slot.occluded_updates += u64::from(update.is_some());
                    }
                }
                PresentOutcome::Failed(code) => {
                    fatal_error = Some(format_device_error(
                        anyhow!("DXGI playback present failed: 0x{code:08x}"),
                        presenter.device_removed_reason(),
                    ));
                    break;
                }
            }
        }

        if hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET {
            fatal_error = Some(format_device_error(
                anyhow!(
                    "DXGI presentation Present failed with device lost HRESULT 0x{:08x}",
                    hr.0 as u32
                ),
                presenter.device_removed_reason(),
            ));
            break;
        }

        if shared.closed.load(AtomicOrdering::Acquire)
            && !shared.drain_on_stop.load(AtomicOrdering::Acquire)
        {
            break;
        }
    }

    // Stop incoming wakes before destroying the HWND.
    shared.hwnd_raw.store(0, AtomicOrdering::Release);
    let used_tearing = presenter.used_tearing_present();

    // Release CUDA-D3D11 interop, D3D11, and DXGI swap chain strictly BEFORE DestroyWindow.
    drop(presenter);
    drop(window_guard);

    let mut report = accountant.finish(&shared.slots, used_tearing);
    if let Some(err) = fatal_error {
        report.last_error = Some(format!("{err:#}"));
        return Err(err);
    }
    Ok(report)
}

#[derive(Clone, Copy)]
struct SlotUpdateMeta {
    patch_rgb: Option<[[u16; 3]; 6]>,
    decoder_timestamp: i64,
    decoded_at: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PresentOutcome {
    Success,
    Occluded,
    Failed(u32),
}

struct SlotAccountant {
    slot: Slot,
    track: u8,
    expected_scene: u8,
    has_ever_updated: bool,
    last_valid_id: Option<u16>,
    last_present_at: Option<Instant>,
    presented_updates: u64,
    occluded_updates: u64,
    failed_updates: u64,
    distinct_presented_ids: u64,
    invalid_markers: u64,
    wrong_track_markers: u64,
    duplicate_ids_on_update: u64,
    out_of_order_ids: u64,
    stale_on_present: u64,
    missing_on_present: u64,
    stale_marker_corruptions: u64,
    first_presented_id: Option<u16>,
    max_present_gap_us: u64,
    decode_to_present_start_us: Vec<u64>,
    decode_to_present_return_us: Vec<u64>,
    events: Vec<PresentEvent>,
}

impl SlotAccountant {
    fn new(slot: Slot, track: u8, expected_scene: u8) -> Self {
        Self {
            slot,
            track,
            expected_scene,
            has_ever_updated: false,
            last_valid_id: None,
            last_present_at: None,
            presented_updates: 0,
            occluded_updates: 0,
            failed_updates: 0,
            distinct_presented_ids: 0,
            invalid_markers: 0,
            wrong_track_markers: 0,
            duplicate_ids_on_update: 0,
            out_of_order_ids: 0,
            stale_on_present: 0,
            missing_on_present: 0,
            stale_marker_corruptions: 0,
            first_presented_id: None,
            max_present_gap_us: 0,
            decode_to_present_start_us: Vec::new(),
            decode_to_present_return_us: Vec::new(),
            events: Vec::new(),
        }
    }
}

struct PresentationAccountant {
    color: PresentationColor,
    window_size: (u32, u32),
    tile_size: (u32, u32),
    adapter_name: String,
    adapter_luid: i64,
    matched_cuda_adapter: bool,
    display_name: Option<String>,
    display_refresh_hz: Option<u32>,
    vsync: bool,
    pair_window_ms: u32,
    pace_buffer_ms: u32,
    allow_tearing_supported: bool,
    present_attempts: u64,
    successful_presents: u64,
    occluded_presents: u64,
    failed_presents: u64,
    both_tracks_fresh_presents: u64,
    one_track_stale_presents: u64,
    both_tracks_stale_presents: u64,
    both_tracks_valid_presents: u64,
    max_inter_track_id_skew: Option<u16>,
    interop_upload_us: Vec<u64>,
    render_and_marker_readback_us: Vec<u64>,
    present_call_us: Vec<u64>,
    slots: [SlotAccountant; 2],
    last_error: Option<String>,
}

impl PresentationAccountant {
    fn new(config: PresentationConfig, window_size: (u32, u32), meta: &PresenterMetadata) -> Self {
        Self {
            window_size,
            tile_size: config.tile_size,
            color: config.color,
            adapter_name: meta.adapter_name.clone(),
            adapter_luid: meta.adapter_luid,
            matched_cuda_adapter: meta.matched_cuda_adapter,
            display_name: meta.display_name.clone(),
            display_refresh_hz: meta.display_refresh_hz,
            vsync: config.vsync,
            pair_window_ms: config.pair_window_ms,
            pace_buffer_ms: config.pace_buffer_ms,
            allow_tearing_supported: meta.allow_tearing_supported,
            present_attempts: 0,
            successful_presents: 0,
            occluded_presents: 0,
            failed_presents: 0,
            both_tracks_fresh_presents: 0,
            one_track_stale_presents: 0,
            both_tracks_stale_presents: 0,
            both_tracks_valid_presents: 0,
            max_inter_track_id_skew: None,
            interop_upload_us: Vec::new(),
            render_and_marker_readback_us: Vec::new(),
            present_call_us: Vec::new(),
            slots: [
                SlotAccountant::new(Slot::Left, config.tracks[0], config.expected_scenes[0]),
                SlotAccountant::new(Slot::Right, config.tracks[1], config.expected_scenes[1]),
            ],
            last_error: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_present(
        &mut self,
        updates: [Option<SlotUpdateMeta>; 2],
        markers: [Option<(u8, u16)>; 2],
        outcome: PresentOutcome,
        interop_upload_us: u64,
        render_and_marker_readback_us: u64,
        present_start: Instant,
        present_return: Instant,
    ) {
        self.present_attempts += 1;
        self.interop_upload_us.push(interop_upload_us);
        self.render_and_marker_readback_us
            .push(render_and_marker_readback_us);

        match outcome {
            PresentOutcome::Occluded => {
                self.occluded_presents += 1;
                for (i, upd) in updates.iter().enumerate() {
                    if upd.is_some() {
                        self.slots[i].occluded_updates += 1;
                        self.slots[i].has_ever_updated = true;
                    }
                }
                return;
            }
            PresentOutcome::Failed(code) => {
                self.failed_presents += 1;
                self.last_error = Some(format!("Present failed with HRESULT 0x{code:08x}"));
                for (i, upd) in updates.iter().enumerate() {
                    if upd.is_some() {
                        self.slots[i].failed_updates += 1;
                        self.slots[i].has_ever_updated = true;
                    }
                }
                return;
            }
            PresentOutcome::Success => {
                self.successful_presents += 1;
                self.present_call_us.push(
                    present_return
                        .saturating_duration_since(present_start)
                        .as_micros() as u64,
                );
            }
        }

        let valid_ids: [Option<u16>; 2] = [
            markers[0]
                .and_then(|(scene, id)| (scene == self.slots[0].expected_scene).then_some(id)),
            markers[1]
                .and_then(|(scene, id)| (scene == self.slots[1].expected_scene).then_some(id)),
        ];
        let both_tracks_valid = valid_ids[0].is_some() && valid_ids[1].is_some();
        if let (Some(l), Some(r)) = (valid_ids[0], valid_ids[1]) {
            self.both_tracks_valid_presents += 1;
            let skew = u16_circular_diff(l, r);
            self.max_inter_track_id_skew =
                Some(self.max_inter_track_id_skew.map_or(skew, |m| m.max(skew)));
        }

        // First pass: evaluate whether each slot freshly advanced on this Present.
        let mut fresh_advances: [Option<(u16, SlotUpdateMeta)>; 2] = [None, None];
        for i in 0..2 {
            let slot = &mut self.slots[i];
            match updates[i] {
                Some(meta) => {
                    slot.has_ever_updated = true;
                    slot.presented_updates += 1;
                    match markers[i] {
                        None => slot.invalid_markers += 1,
                        Some((scene, _)) if scene != slot.expected_scene => {
                            slot.wrong_track_markers += 1;
                        }
                        Some((_, id)) => match slot.last_valid_id {
                            None => {
                                fresh_advances[i] = Some((id, meta));
                            }
                            Some(prev) => match compare_u16_id(prev, id) {
                                Ordering::Greater => {
                                    fresh_advances[i] = Some((id, meta));
                                }
                                Ordering::Equal => {
                                    slot.duplicate_ids_on_update += 1;
                                }
                                Ordering::Less => {
                                    slot.out_of_order_ids += 1;
                                }
                            },
                        },
                    }
                }
                None => {
                    if !slot.has_ever_updated {
                        slot.missing_on_present += 1;
                    } else {
                        slot.stale_on_present += 1;
                        if let Some(prev) = slot.last_valid_id
                            && valid_ids[i] != Some(prev)
                        {
                            slot.stale_marker_corruptions += 1;
                        }
                    }
                }
            }
        }

        let fresh_count =
            usize::from(fresh_advances[0].is_some()) + usize::from(fresh_advances[1].is_some());
        match fresh_count {
            2 => self.both_tracks_fresh_presents += 1,
            1 => self.one_track_stale_presents += 1,
            _ => self.both_tracks_stale_presents += 1,
        }

        // Second pass: commit advancing verified PresentEvents with joint freshness context.
        for (i, advance) in fresh_advances.iter().enumerate() {
            let Some((id, meta)) = *advance else { continue };
            let peer_also_fresh = fresh_advances[1 - i].is_some();
            let slot = &mut self.slots[i];
            slot.distinct_presented_ids += 1;
            slot.first_presented_id.get_or_insert(id);
            slot.last_valid_id = Some(id);
            if let Some(prev_at) = slot.last_present_at {
                let gap = present_return
                    .saturating_duration_since(prev_at)
                    .as_micros() as u64;
                slot.max_present_gap_us = slot.max_present_gap_us.max(gap);
            }
            slot.last_present_at = Some(present_return);
            slot.decode_to_present_start_us.push(
                present_start
                    .saturating_duration_since(meta.decoded_at)
                    .as_micros() as u64,
            );
            slot.decode_to_present_return_us.push(
                present_return
                    .saturating_duration_since(meta.decoded_at)
                    .as_micros() as u64,
            );
            slot.events.push(PresentEvent {
                patch_rgb: meta.patch_rgb,
                marker_id: id,
                decoder_timestamp: meta.decoder_timestamp,
                decoded_at: meta.decoded_at,
                present_start,
                present_return,
                both_tracks_valid,
                peer_also_fresh,
            });
        }
    }

    fn finish(
        self,
        shared_slots: &[Arc<SlotShared>; 2],
        used_tearing_present: bool,
    ) -> PresentationReport {
        let slots = std::array::from_fn(|i| {
            let acc = &self.slots[i];
            let guard = shared_slots[i]
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let pending = guard.pacer.len() as u64;
            let pacer_stats = guard.pacer.stats();
            SlotReport {
                slot: acc.slot.name(),
                track: acc.track,
                expected_scene: acc.expected_scene,
                coded_size: guard.coded,
                submitted_from_decoder: guard.submitted_from_decoder,
                dropped_before_present: guard.dropped_before_present,
                paced_queue_drops: pacer_stats.queue_drops,
                paced_catchup_drops: pacer_stats.catchup_drops,
                paced_clock_resets: pacer_stats.clock_resets,
                paced_hold_clamps: pacer_stats.hold_clamps,
                max_paced_queue_depth: pacer_stats.max_queue_depth,
                dropped_after_close: guard.dropped_after_close,
                unpresented_pending_at_close: pending,
                presented_updates: acc.presented_updates,
                last_update_at: acc.last_present_at,
                occluded_updates: acc.occluded_updates,
                failed_updates: acc.failed_updates,
                distinct_presented_ids: acc.distinct_presented_ids,
                invalid_markers: acc.invalid_markers,
                wrong_track_markers: acc.wrong_track_markers,
                duplicate_ids_on_update: acc.duplicate_ids_on_update,
                out_of_order_ids: acc.out_of_order_ids,
                stale_on_present: acc.stale_on_present,
                missing_on_present: acc.missing_on_present,
                stale_marker_corruptions: acc.stale_marker_corruptions,
                first_presented_id: acc.first_presented_id,
                last_presented_id: acc.last_valid_id,
                decode_to_present_start: TimingStats::from_values(
                    acc.decode_to_present_start_us.clone(),
                ),
                decode_to_present_return: TimingStats::from_values(
                    acc.decode_to_present_return_us.clone(),
                ),
                max_present_gap_us: acc.max_present_gap_us,
                events: acc.events.clone(),
            }
        });

        PresentationReport {
            class_name: WINDOW_CLASS_NAME.to_owned(),
            color: self.color,
            pid: unsafe { GetCurrentProcessId() },
            window_size: self.window_size,
            tile_size: self.tile_size,
            adapter_name: self.adapter_name,
            adapter_luid: self.adapter_luid,
            matched_cuda_adapter: self.matched_cuda_adapter,
            display_name: self.display_name,
            display_refresh_hz: self.display_refresh_hz,
            swap_effect: "FLIP_DISCARD",
            vsync: self.vsync,
            pair_window_ms: self.pair_window_ms,
            pace_buffer_ms: self.pace_buffer_ms,
            allow_tearing_supported: self.allow_tearing_supported,
            used_tearing_present,
            present_attempts: self.present_attempts,
            successful_presents: self.successful_presents,
            occluded_presents: self.occluded_presents,
            failed_presents: self.failed_presents,
            both_tracks_fresh_presents: self.both_tracks_fresh_presents,
            one_track_stale_presents: self.one_track_stale_presents,
            both_tracks_stale_presents: self.both_tracks_stale_presents,
            both_tracks_valid_presents: self.both_tracks_valid_presents,
            max_inter_track_id_skew: self.max_inter_track_id_skew,
            interop_upload: TimingStats::from_values(self.interop_upload_us),
            render_and_marker_readback: TimingStats::from_values(
                self.render_and_marker_readback_us,
            ),
            present_call: TimingStats::from_values(self.present_call_us),
            slots,
            last_error: self.last_error,
        }
    }
}

/// Recover a checked `(scene, id)` pair from 32 backbuffer cell-center luma samples.
/// Matches `window_capture::checked_marker` and `clocked::decode_marker`.
pub(super) fn decode_checked_marker(samples: &[u8; MARKER_CELLS]) -> Option<(u8, u16)> {
    let mut word = 0u32;
    for &sample in samples {
        if (80..=176).contains(&sample) {
            return None;
        }
        word = (word << 1) | u32::from(sample > 176);
    }
    let [tag, hi, lo, checksum] = word.to_be_bytes();
    if !matches!(tag, 0xa1 | 0xa2) || checksum != (tag ^ hi ^ lo ^ 0x5a) {
        return None;
    }
    Some((tag & 0x0f, u16::from_be_bytes([hi, lo])))
}

pub(super) fn marker_bounds(tile_width: u32, tile_height: u32) -> (u32, u32) {
    let marker_width = ((MARKER_CELLS as u64 * u64::from(MARKER_BASE_CELL) * u64::from(tile_width))
        / u64::from(MARKER_BASE_WIDTH)) as u32;
    let marker_height = (u64::from(MARKER_BASE_CELL) * u64::from(tile_height))
        .div_ceil(u64::from(MARKER_BASE_HEIGHT))
        .min(u64::from(tile_height)) as u32;
    (marker_width, marker_height)
}

pub(super) fn marker_sample_x(cell: u32, tile_width: u32) -> u32 {
    (((u64::from(MARKER_X0) + u64::from(MARKER_DX) * u64::from(cell)) * u64::from(tile_width))
        / u64::from(MARKER_BASE_WIDTH))
    .min(u64::from(tile_width) - 1) as u32
}

pub(super) fn marker_sample_y(tile_height: u32) -> u32 {
    ((u64::from(MARKER_Y) * u64::from(tile_height)) / u64::from(MARKER_BASE_HEIGHT))
        .min(u64::from(tile_height) - 1) as u32
}

pub(crate) fn compare_u16_id(prev: u16, curr: u16) -> Ordering {
    if curr == prev {
        Ordering::Equal
    } else if curr.wrapping_sub(prev) < 0x8000 {
        Ordering::Greater
    } else {
        Ordering::Less
    }
}

pub(crate) fn u16_circular_diff(a: u16, b: u16) -> u16 {
    a.wrapping_sub(b).min(b.wrapping_sub(a))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use windows::core::s;

    fn encode_samples(scene: u8, id: u16) -> [u8; MARKER_CELLS] {
        let [hi, lo] = id.to_be_bytes();
        let tag = 0xa0 | scene;
        let word = u32::from_be_bytes([tag, hi, lo, tag ^ hi ^ lo ^ 0x5a]);
        std::array::from_fn(|i| if (word >> (31 - i)) & 1 != 0 { 242 } else { 19 })
    }

    fn dummy_meta() -> PresenterMetadata {
        PresenterMetadata {
            adapter_name: "Test GPU".to_owned(),
            adapter_luid: 1,
            matched_cuda_adapter: true,
            display_name: Some("\\\\.\\DISPLAY1".to_owned()),
            display_refresh_hz: Some(60),
            allow_tearing_supported: true,
        }
    }

    #[test]
    fn sink_and_tap_are_send() {
        fn assert_send<T: Send>() {}
        assert_send::<PresentationSink>();
        assert_send::<SurfaceTap>();
        assert_send::<PresentationReport>();
    }

    #[test]
    fn marker_decoder_accepts_bt709_levels_and_rejects_idle() {
        for scene in [1u8, 2u8] {
            for id in [0u16, 1, 255, 256, 1234, u16::MAX] {
                let samples = encode_samples(scene, id);
                assert_eq!(decode_checked_marker(&samples), Some((scene, id)));
            }
        }
        let idle: [u8; MARKER_CELLS] = std::array::from_fn(|i| {
            if (INVALID_MARKER_WORD >> (31 - i)) & 1 != 0 {
                255
            } else {
                0
            }
        });
        assert_eq!(decode_checked_marker(&idle), None);
        assert_eq!(decode_checked_marker(&[128u8; MARKER_CELLS]), None);
    }

    #[test]
    fn accountant_discloses_fresh_stale_out_of_order_occluded_and_failed() {
        let cfg = PresentationConfig::default();
        let mut acc = PresentationAccountant::new(cfg, (1280, 360), &dummy_meta());
        let t0 = Instant::now();
        let upd = |ts: i64, off_ms: u64| {
            Some(SlotUpdateMeta {
                patch_rgb: None,
                decoder_timestamp: ts,
                decoded_at: t0 + Duration::from_millis(off_ms),
            })
        };

        // 1. Left arrives first while right is still missing.
        acc.record_present(
            [upd(0, 10), None],
            [Some((1, 10)), None],
            PresentOutcome::Success,
            100,
            200,
            t0 + Duration::from_millis(11),
            t0 + Duration::from_millis(12),
        );
        assert_eq!(acc.one_track_stale_presents, 1);
        assert_eq!(acc.both_tracks_valid_presents, 0);
        assert_eq!(acc.slots[0].distinct_presented_ids, 1);
        assert_eq!(acc.slots[1].missing_on_present, 1);

        // 2. Both tracks update and advance cleanly.
        acc.record_present(
            [upd(1500, 26), upd(1500, 26)],
            [Some((1, 11)), Some((2, 10))],
            PresentOutcome::Success,
            100,
            200,
            t0 + Duration::from_millis(27),
            t0 + Duration::from_millis(28),
        );
        assert_eq!(acc.both_tracks_fresh_presents, 1);
        assert_eq!(acc.both_tracks_valid_presents, 1);
        assert_eq!(acc.max_inter_track_id_skew, Some(1));
        assert!(acc.slots[0].events[1].both_tracks_valid);
        assert!(acc.slots[0].events[1].peer_also_fresh);

        // 3. Right updates while left stays stale on its previous frame.
        acc.record_present(
            [None, upd(3000, 42)],
            [Some((1, 11)), Some((2, 11))],
            PresentOutcome::Success,
            100,
            200,
            t0 + Duration::from_millis(43),
            t0 + Duration::from_millis(44),
        );
        assert_eq!(acc.one_track_stale_presents, 2);
        assert_eq!(acc.both_tracks_valid_presents, 2);
        assert_eq!(acc.slots[0].stale_on_present, 1);
        assert!(!acc.slots[1].events[1].peer_also_fresh);

        // 4. Left updates with backward/out-of-order ID, right updates with duplicate ID -> both stale.
        acc.record_present(
            [upd(4500, 58), upd(4500, 58)],
            [Some((1, 9)), Some((2, 11))],
            PresentOutcome::Success,
            100,
            200,
            t0 + Duration::from_millis(59),
            t0 + Duration::from_millis(60),
        );
        assert_eq!(acc.both_tracks_stale_presents, 1);
        assert_eq!(acc.slots[0].out_of_order_ids, 1);
        assert_eq!(acc.slots[1].duplicate_ids_on_update, 1);

        // 5. Occluded and failed presents are disclosed and never counted as successful.
        acc.record_present(
            [upd(6000, 74), None],
            [Some((1, 12)), Some((2, 11))],
            PresentOutcome::Occluded,
            100,
            200,
            t0 + Duration::from_millis(75),
            t0 + Duration::from_millis(76),
        );
        acc.record_present(
            [None, upd(7500, 90)],
            [Some((1, 12)), Some((2, 12))],
            PresentOutcome::Failed(0x887A_0005),
            100,
            200,
            t0 + Duration::from_millis(91),
            t0 + Duration::from_millis(92),
        );
        assert_eq!(acc.successful_presents, 4);
        assert_eq!(acc.occluded_presents, 1);
        assert_eq!(acc.failed_presents, 1);
        assert_eq!(acc.slots[0].occluded_updates, 1);
        assert_eq!(acc.slots[1].failed_updates, 1);
        assert_eq!(acc.slots[0].distinct_presented_ids, 2);
        assert_eq!(acc.slots[1].distinct_presented_ids, 2);
    }

    #[test]
    fn embedded_backbuffer_tracks_panel_pixels_within_bounds() {
        let tile = PresentationConfig::default().tile_size;
        let embedded = PresentationWindow::Embedded { panel: 1, tiles: 2 };
        assert_eq!(embedded.buffer_size(tile, Some((1919, 1080))), (1919, 1080));
        assert_eq!(embedded.buffer_size(tile, Some((7680, 4320))), (3840, 2160));
        assert_eq!(embedded.buffer_size(tile, Some((0, 0))), (64, 64));
        assert_eq!(
            PresentationWindow::Fixture.buffer_size(tile, None),
            (tile.0 * 2, tile.1)
        );
    }

    #[test]
    fn config_validation_bounds_pace_buffer_and_preserves_pair_window() {
        let mut cfg = PresentationConfig::default();
        assert_eq!(cfg.pace_buffer_ms, 0);
        assert_eq!(cfg.pair_window_ms, 0);
        assert!(cfg.validate().is_ok());

        cfg.pair_window_ms = 4;
        assert!(cfg.validate().is_ok());

        cfg.pace_buffer_ms = 6;
        assert!(
            cfg.validate().is_err(),
            "pair_window_ms and pace_buffer_ms must not both be enabled"
        );

        cfg.pair_window_ms = 0;
        for valid in [1, 6, 10, 16] {
            cfg.pace_buffer_ms = valid;
            assert!(cfg.validate().is_ok(), "pace_buffer_ms={valid} should pass");
        }

        cfg.pace_buffer_ms = 17;
        assert!(
            cfg.validate().is_err(),
            "pace_buffer_ms > 16 must be rejected"
        );
    }

    #[test]
    fn present_hlsl_shaders_compile_with_d3dcompile() {
        let vs = d3d::compile_shader("vs_main", s!("vs_main"), s!("vs_5_0"))
            .expect("present vs_main compiles");
        let ps = d3d::compile_shader("ps_main", s!("ps_main"), s!("ps_5_0"))
            .expect("present ps_main compiles");
        assert!(!d3d::blob_bytes(&vs).is_empty());
        assert!(!d3d::blob_bytes(&ps).is_empty());
    }

    #[test]
    fn format_device_error_preserves_original_and_attaches_removed_reason() {
        let plain = format_device_error(anyhow!("Present failed: 0x887a0005"), None);
        assert_eq!(format!("{plain:#}"), "Present failed: 0x887a0005");

        let removed =
            format_device_error(anyhow!("Present failed: 0x887a0005"), Some(0x887a_0006));
        let rendered = format!("{removed:#}");
        assert!(rendered.contains("GetDeviceRemovedReason=0x887a0006"), "{rendered}");
        assert!(rendered.contains("Present failed: 0x887a0005"), "{rendered}");
    }

    #[test]
    fn failed_d3d_device_fails_open_prepared_before_cuda_primary_retain() {
        let device = PresentationDevice::failed_for_test(
            "D3D11CreateDevice(presentation) failed with HRESULT 0x8007000e",
        );
        let err = match PresentationSink::open_prepared(PresentationConfig::default(), device) {
            Ok(_) => panic!("expected D3D11 failure"),
            Err(err) => err,
        };
        assert!(
            format!("{err:#}").contains("0x8007000e"),
            "unexpected error: {err:#}"
        );
    }
}
