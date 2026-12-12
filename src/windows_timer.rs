use windows_sys::Win32::Media::{TIMERR_NOERROR, timeBeginPeriod, timeEndPeriod};

/// Scoped 1 ms Windows multimedia timer period acquired only during active media pacing.
pub(crate) struct TimerPeriodGuard {
    active: bool,
}

impl TimerPeriodGuard {
    pub(crate) fn acquire() -> Self {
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
