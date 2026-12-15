/// NVENC's CBR request is approximate on busy scenes. Use emitted
/// bytes per encoded picture at the configured cadence to correct overshoot.
#[derive(Default)]
pub struct EncodedRate {
    grant: u32,
    setting: u32,
    pictures: u32,
    bytes: u64,
    adjustments: u32,
}

impl EncodedRate {
    /// Update the requested rate on a grant change or after a pause.
    pub fn target(&mut self, grant: u32, resumed: bool) -> u32 {
        if self.grant != grant || resumed {
            self.setting = if resumed || self.grant == 0 || grant == 0 {
                grant
            } else {
                (u64::from(self.setting) * u64::from(grant) / u64::from(self.grant))
                    .clamp(1, u64::from(grant)) as u32
            };
            self.grant = grant;
            self.pictures = 0;
            self.bytes = 0;
        }
        self.setting
    }

    /// Count a frame encoded at the corrected rate, including media header bytes.
    pub fn observe(&mut self, bytes: usize, fps: u32) {
        if self.grant == 0 || fps == 0 {
            return;
        }
        self.pictures += 1;
        self.bytes = self.bytes.saturating_add(bytes as u64);
        if self.pictures < fps.div_ceil(4) {
            return;
        }
        let actual = (u128::from(self.bytes) * 8 * u128::from(fps)
            / (1000 * u128::from(self.pictures)))
        .min(u128::from(u32::MAX)) as u64;
        let grant = u64::from(self.grant);
        let setting = u64::from(self.setting);
        let next = if actual * 100 > grant * 103 {
            (setting * grant / actual).max((setting * 2 / 3).max(1))
        } else if actual * 100 < grant * 94 {
            // A busy picture can exceed a low grant even at maximum
            // quantization. Repeated corrections then drive the setting
            // near zero. Once output is genuinely below budget, allow
            // recovery by 5% of the grant even from that state. Keep the
            // usual proportional limit above half rate.
            let step = (setting / 10).max(grant / 20).max(1);
            let shortfall = grant - actual;
            let rise = (setting * shortfall / actual.max(1))
                .max(shortfall / 10)
                .max(1);
            setting + rise.min(step)
        } else {
            setting
        }
        .min(grant) as u32;
        self.adjustments = self
            .adjustments
            .saturating_add(u32::from(next != self.setting));
        self.setting = next;
        self.pictures = 0;
        self.bytes = 0;
    }
    pub fn adjustments(&self) -> u32 {
        self.adjustments
    }
}

/// Rate for reference pictures following the initial keyframe on a cold TCP
/// carrier. The first five 33 ms steps let the congestion window grow.
pub fn cold_reference_kbps(grant: u32, fps: u32, source_ticks_since_resume: u64) -> u32 {
    let first = grant.min((fps.saturating_mul(8_000) / 120).max(1));
    let step = (source_ticks_since_resume.saturating_mul(30) / u64::from(fps.max(1))).min(5);
    first + (u64::from(grant - first) * step / 5) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_scene_corrects_overshoot_and_stays_within_the_new_grant() {
        let mut rate = EncodedRate::default();
        rate.target(7_500, true);
        for _ in 0..15 {
            rate.observe(17_000, 60); // 8.16 Mbps on a 7.5 Mbps grant
        }
        let corrected = rate.target(7_500, false);
        assert_eq!(corrected, 6_893);
        for _ in 0..15 {
            rate.observe(15_625, 60); // now at the requested rate
        }
        assert_eq!(rate.target(7_500, false), corrected);
        assert_eq!(rate.target(3_750, false), corrected / 2);
        for _ in 0..60 {
            rate.observe(0, 60);
        }
        assert_eq!(rate.target(3_750, false), 3_750);
        assert_eq!(rate.target(0, true), 0);
    }

    #[test]
    fn recovery_after_a_minimum_payload_is_bounded_even_from_a_tiny_setting() {
        let mut rate = EncodedRate::default();
        rate.target(1_568, true);
        for _ in 0..60 * 15 {
            rate.observe(4_375, 60); // ~2.1 Mbps despite the requested cut
        }
        assert!(rate.target(1_568, false) < 10);
        let restored = rate.target(7_500, false);
        for _ in 0..15 {
            rate.observe(4_375, 60);
        }
        assert_eq!(rate.target(7_500, false), restored + 375);
        for _ in 0..60 * 5 {
            rate.observe(4_375, 60);
        }
        assert_eq!(rate.target(7_500, false), 7_500);
    }
}
