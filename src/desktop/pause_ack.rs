//! Windows native-share receipts. One pagefile-backed counter per helper.
//! Only the stdin reader advances it, in Pause/Resume sequence order. A gap
//! or late closure can never be covered up by a subsequent command.
use std::{
    ffi::c_void,
    io,
    os::windows::io::{FromRawHandle, OwnedHandle},
    ptr::{self, NonNull},
    sync::atomic::{AtomicU64, Ordering},
};

use super::PauseGate;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, INVALID_HANDLE_VALUE};

// Keep these bindings local to the two Windows builds. The desktop and
// capture feature sets do not enable Win32_System_Memory or WindowsProgramming.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileMappingW(
        file: *mut c_void,
        attributes: *const c_void,
        protection: u32,
        high: u32,
        low: u32,
        name: *const u16,
    ) -> *mut c_void;
    fn OpenFileMappingW(access: u32, inherit: i32, name: *const u16) -> *mut c_void;
    fn MapViewOfFile(
        mapping: *mut c_void,
        access: u32,
        high: u32,
        low: u32,
        bytes: usize,
    ) -> *mut c_void;
    fn UnmapViewOfFile(base: *const c_void) -> i32;
}
windows::core::link!("api-ms-win-core-realtime-l1-1-1.dll" "system" fn QueryUnbiasedInterruptTimePrecise(time: *mut u64));

/// Common to both processes, in 100 ns units. Sleep and hibernation do not
/// spend the watchdog's budget, including a suspend between write and read.
pub fn awake_ticks() -> u64 {
    let mut time = 0;
    // SAFETY: the OS writes one u64 to our stack.
    unsafe { QueryUnbiasedInterruptTimePrecise(&mut time) };
    time
}

pub const SECOND: u64 = 10_000_000;

pub struct PauseAck {
    _mapping: OwnedHandle,
    view: NonNull<AtomicU64>,
}

// SAFETY: a view is process-wide. The owner unmaps it only after its last
// borrow ends and the only access to the shared word is atomic.
unsafe impl Send for PauseAck {}

impl PauseAck {
    pub fn create() -> io::Result<(Self, String)> {
        let id = super::nonce();
        Ok((Self::map(&id, true)?, id))
    }

    pub fn open(id: &str) -> io::Result<Self> {
        Self::map(id, false)
    }

    fn map(id: &str, create: bool) -> io::Result<Self> {
        const PAGE_READWRITE: u32 = 4;
        const FILE_MAP_WRITE: u32 = 2;
        const BYTES: usize = size_of::<AtomicU64>();
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let name: Vec<_> = format!("Local\\Noise.SharePause.{id}\0")
            .encode_utf16()
            .collect();
        // SAFETY: a terminated local name, no inherited handles and a
        // zero-initialized pagefile mapping large enough for one aligned word.
        unsafe {
            let raw = if create {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE.0,
                    ptr::null(),
                    PAGE_READWRITE,
                    0,
                    BYTES as u32,
                    name.as_ptr(),
                )
            } else {
                OpenFileMappingW(FILE_MAP_WRITE, 0, name.as_ptr())
            };
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mapping = OwnedHandle::from_raw_handle(raw);
            if create && GetLastError() == ERROR_ALREADY_EXISTS {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            let address = MapViewOfFile(raw, FILE_MAP_WRITE, 0, 0, BYTES);
            let view = NonNull::new(address.cast()).ok_or_else(io::Error::last_os_error)?;
            Ok(Self {
                _mapping: mapping,
                view,
            })
        }
    }

    fn counter(&self) -> &AtomicU64 {
        // SAFETY: the page-aligned mapping lives as long as self.
        unsafe { self.view.as_ref() }
    }

    pub fn confirmed(&self, seq: u64) -> bool {
        self.counter().load(Ordering::Acquire) >= seq
    }

    /// The shell numbers only Pause and Resume, starting at 1. Resume
    /// advances the sequence too, but cannot skip a missed Pause. Record the
    /// deadline decision under the same lock as the gate transition.
    pub fn request(&self, gate: &PauseGate, seq: u64, paused: bool, due: u64) -> io::Result<bool> {
        let mut recorded = false;
        let accepted = gate.request_with_receipt(seq, paused, || {
            recorded = (!paused || awake_ticks() <= due)
                && self
                    .counter()
                    .compare_exchange(seq - 1, seq, Ordering::Release, Ordering::Relaxed)
                    .is_ok();
        });
        if accepted && !recorded {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(accepted)
    }
}

impl Drop for PauseAck {
    fn drop(&mut self) {
        // SAFETY: this is our one view and no reference to it remains.
        unsafe { UnmapViewOfFile(self.view.as_ptr().cast()) };
    }
}
