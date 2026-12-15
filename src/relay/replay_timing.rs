//! Synthetic game Opus handoff measurements for test-three-share-replay.
//! Leg zero is receipt by the relay. Positive legs are receipt at the
//! individual WebRTC gateway, before its media channel and RTP processing.
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(crate) struct Timing {
    track: u8,
    leg: u64,
    start: Instant,
    epoch: Duration,
    previous: Option<Instant>,
    peak: (Duration, Duration),
    count: u32,
}

impl Timing {
    pub(crate) fn local(conn: &quinn::Connection, track: u8, leg: u64) -> Option<Self> {
        if !(121..=123).contains(&track)
            || !conn.remote_address().ip().is_loopback()
            || std::env::var("NOISE_TEST_TRACE_AUDIO_ROUNDS").as_deref() != Ok("1")
            || std::env::var("NOISE_TEST_GAME_AUDIO").as_deref() != Ok("1")
        {
            return None;
        }
        Some(Self {
            track,
            leg,
            start: Instant::now(),
            epoch: SystemTime::now().duration_since(UNIX_EPOCH).ok()?,
            previous: None,
            peak: (Duration::ZERO, Duration::ZERO),
            count: 0,
        })
    }

    pub(crate) fn arrival(&mut self) {
        if self.count >= 72_000 {
            return;
        }
        let now = Instant::now();
        self.count += 1;
        if let Some(prev) = self.previous.replace(now) {
            let gap = now.duration_since(prev);
            if gap > self.peak.0 {
                self.peak = (gap, self.epoch + now.duration_since(self.start));
            }
        }
        // No per-packet output or payload inspection. Keep the prior
        // arrival across windows so the boundary gap is measured too.
        if self.count.is_multiple_of(100) {
            eprintln!(
                "RTC_AUDIO track={} leg={} received={} gap_us={} at_us={}",
                self.track,
                self.leg,
                self.count,
                self.peak.0.as_micros(),
                self.peak.1.as_micros()
            );
            self.peak = (Duration::ZERO, Duration::ZERO);
        }
    }
}
