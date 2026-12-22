//! Message-aware high-resolution pacing for capture and presentation.
use std::{ffi::c_void, ptr, time::Duration};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CREATE_WAITABLE_TIMER_MANUAL_RESET, SetWaitableTimer,
    TIMER_ALL_ACCESS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, QS_ALLINPUT,
};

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
pub(crate) struct WaitableTimer {
    handle: HANDLE,
}

/// Pace the synthetic publisher with the same one-shot timer as generated
/// capture. The worker has no message pump. On an unexpected message or an
/// unavailable timer, sleep out the remainder of the original interval.
pub fn replay_pacer() -> impl Fn(std::time::Instant) {
    let timer = WaitableTimer::create();
    move |due| {
        if let Some(timer) = timer.as_ref() {
            timer.wait_for_message_or_duration(due.saturating_duration_since(std::time::Instant::now()));
        }
        if let Some(left) = due.checked_duration_since(std::time::Instant::now()) {
            std::thread::sleep(left);
        }
    }
}

impl WaitableTimer {
    pub(crate) fn create() -> Option<Self> {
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
    pub(crate) fn wait_for_message_or_duration(&self, duration: Duration) {
        Self::wait(Some(self), None, duration);
    }

    /// Also wake for a capture notification, even if the high-resolution
    /// timer is unavailable. The caller owns the event throughout the wait.
    pub(crate) fn wait(
        timer: Option<&Self>,
        event: Option<&std::os::windows::io::OwnedHandle>,
        duration: Duration,
    ) {
        use std::os::windows::io::AsRawHandle;
        if duration.is_zero() {
            return;
        }
        let ticks_100ns = (duration.as_nanos() / 100).clamp(1, i64::MAX as u128) as i64;
        let due_time = -ticks_100ns;
        let fallback_ms = duration
            .as_millis()
            .saturating_add(2)
            .min(u128::from(u32::MAX - 1)) as u32;
        let mut handles = [HANDLE::default(); 2];
        let mut count = 0;
        // SAFETY: valid owned timer handle; negative `due_time` requests a relative one-shot timer.
        if let Some(timer) = timer
            && unsafe { SetWaitableTimer(timer.handle, &due_time, 0, None, None, false) }.is_ok()
        {
            handles[count] = timer.handle;
            count += 1;
        }
        if let Some(event) = event {
            handles[count] = HANDLE(event.as_raw_handle());
            count += 1;
        }
        // SAFETY: both handles remain owned and open until this call returns.
        unsafe {
            let _ = MsgWaitForMultipleObjectsEx(
                Some(&handles[..count]),
                fallback_ms,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            );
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::time::Instant;
    use windows::Win32::Foundation::WAIT_TIMEOUT;
    use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};

    #[test]
    fn capture_wakes_for_pending_and_new_frames_even_without_a_timer() {
        let timer = WaitableTimer::create().expect("Windows waitable timer");
        for clock in [Some(&timer), None] {
            // SAFETY: the unnamed auto-reset event is owned until both waits finish.
            let event = unsafe {
                OwnedHandle::from_raw_handle(CreateEventW(None, false, true, None).unwrap().0)
            };
            let wait = || {
                let start = Instant::now();
                WaitableTimer::wait(clock, Some(&event), Duration::from_secs(3));
                assert!(start.elapsed() < Duration::from_secs(2));
                // SAFETY: the event is still owned. The wake consumed its signal.
                assert_eq!(unsafe { WaitForSingleObject(HANDLE(event.as_raw_handle()), 0) }, WAIT_TIMEOUT);
            };
            wait();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    std::thread::sleep(Duration::from_millis(10));
                    // SAFETY: the scoped worker borrows the live event.
                    unsafe { SetEvent(HANDLE(event.as_raw_handle())).unwrap() };
                });
                wait();
            });
        }
    }
}
