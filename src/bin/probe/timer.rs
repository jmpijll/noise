//! Mandatory 1 ms Windows timer resolution, shared by the probe binaries.
use anyhow::{Result, ensure};

pub(crate) struct TimerResolution;

impl TimerResolution {
    pub(crate) fn acquire() -> Result<Self> {
        // winmm takes a millisecond count and no pointers; balance every
        // successful request when this measurement finishes.
        ensure!(
            unsafe { windows_sys::Win32::Media::timeBeginPeriod(1) } == 0,
            "cannot request 1 ms timer resolution"
        );
        Ok(Self)
    }
}

impl Drop for TimerResolution {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Media::timeEndPeriod(1) };
    }
}
