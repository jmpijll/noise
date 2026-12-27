//! Remembered WebView page zoom (W198: 80-200%, default 100%).
//!
//! Pure math and keyboard-shortcut logic so bounds, stepping, DPI-aware caption
//! reserve calculations and shortcuts are unit tested without a WebView2 host.

use super::caption;

/// Minimum allowed zoom percentage (W198).
pub const MIN_PERCENT: u16 = 80;
/// Maximum allowed zoom percentage (W198).
pub const MAX_PERCENT: u16 = 200;
/// Default zoom percentage.
pub const DEFAULT_PERCENT: u16 = 100;

/// Discrete keyboard zoom steps matching Noise for Mac (`HostZoom.steps`).
pub const STEPS: &[u16] = &[80, 90, 100, 110, 125, 150, 175, 200];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoomAction {
    In,
    Out,
    Reset,
}

/// Clamp a zoom percentage into `[80, 200]`.
pub const fn clamp_percent(percent: u16) -> u16 {
    if percent < MIN_PERCENT {
        MIN_PERCENT
    } else if percent > MAX_PERCENT {
        MAX_PERCENT
    } else {
        percent
    }
}

/// Convert a WebView2 `ZoomFactor` (`0.8..=2.0`) to a clamped whole percentage.
pub fn from_factor(factor: f64) -> u16 {
    if !factor.is_finite() || factor <= 0.0 {
        return DEFAULT_PERCENT;
    }
    let rounded = (factor * 100.0).round();
    if rounded <= f64::from(MIN_PERCENT) {
        MIN_PERCENT
    } else if rounded >= f64::from(MAX_PERCENT) {
        MAX_PERCENT
    } else {
        rounded as u16
    }
}

/// Convert a zoom percentage to a WebView2 `ZoomFactor`.
pub fn to_factor(percent: u16) -> f64 {
    f64::from(clamp_percent(percent)) / 100.0
}

/// Apply a zoom keyboard action to `current` percentage.
pub fn step(current: u16, action: ZoomAction) -> u16 {
    let current = clamp_percent(current);
    match action {
        ZoomAction::In => STEPS
            .iter()
            .copied()
            .find(|&s| s > current)
            .unwrap_or(MAX_PERCENT),
        ZoomAction::Out => STEPS
            .iter()
            .rev()
            .copied()
            .find(|&s| s < current)
            .unwrap_or(MIN_PERCENT),
        ZoomAction::Reset => DEFAULT_PERCENT,
    }
}

/// Map a Win32 virtual key + modifiers in `AcceleratorKeyPressed` to a zoom
/// action: `Ctrl`+`+`/`=` (including numpad `+`), `Ctrl`+`-` (including numpad
/// `-`), and `Ctrl`+`0` (including numpad `0`).
pub fn shortcut_action(
    vk: u32,
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
    repeat: bool,
) -> Option<ZoomAction> {
    const VK_0: u32 = 0x30;
    const VK_NUMPAD0: u32 = 0x60;
    const VK_ADD: u32 = 0x6B;
    const VK_SUBTRACT: u32 = 0x6D;
    const VK_OEM_PLUS: u32 = 0xBB;
    const VK_OEM_MINUS: u32 = 0xBD;

    if !ctrl || alt || win || repeat {
        return None;
    }
    match vk {
        // Shift+= is '+' on standard keyboards; allow both Ctrl+= and Ctrl++.
        VK_OEM_PLUS => Some(ZoomAction::In),
        VK_ADD if !shift => Some(ZoomAction::In),
        VK_OEM_MINUS | VK_SUBTRACT if !shift => Some(ZoomAction::Out),
        VK_0 | VK_NUMPAD0 if !shift => Some(ZoomAction::Reset),
        _ => None,
    }
}

/// CSS px width that a zoom-aware page should reserve (`--caption-reserve`) so
/// three OS-standard native caption buttons never overlap header controls at
/// `zoom_percent` and monitor DPI `dpi_scale`.
pub fn caption_reserve_css(zoom_percent: u16, dpi_scale: f64) -> i32 {
    let scale = if dpi_scale.is_finite() && dpi_scale > 0.0 {
        dpi_scale
    } else {
        1.0
    };
    let zoom = to_factor(zoom_percent);
    let phys_total = 3.0 * (caption::BUTTON_W * scale).round();
    (phys_total / (scale * zoom)).ceil() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_and_converts_zoom_factors() {
        assert_eq!(clamp_percent(25), 80);
        assert_eq!(clamp_percent(80), 80);
        assert_eq!(clamp_percent(125), 125);
        assert_eq!(clamp_percent(200), 200);
        assert_eq!(clamp_percent(500), 200);

        assert_eq!(from_factor(0.5), 80);
        assert_eq!(from_factor(0.8), 80);
        assert_eq!(from_factor(1.0), 100);
        assert_eq!(from_factor(1.25), 125);
        assert_eq!(from_factor(2.0), 200);
        assert_eq!(from_factor(3.5), 200);
        assert_eq!(from_factor(f64::NAN), 100);
        assert_eq!(from_factor(-1.0), 100);

        assert!((to_factor(80) - 0.8).abs() < 1e-9);
        assert!((to_factor(200) - 2.0).abs() < 1e-9);
    }

    #[test]
    fn steps_follow_mac_scale_and_reset_to_100() {
        let mut z = 100;
        let mut up = Vec::new();
        for _ in 0..8 {
            z = step(z, ZoomAction::In);
            up.push(z);
        }
        assert_eq!(up, vec![110, 125, 150, 175, 200, 200, 200, 200]);

        let mut down = Vec::new();
        for _ in 0..9 {
            z = step(z, ZoomAction::Out);
            down.push(z);
        }
        assert_eq!(down, vec![175, 150, 125, 110, 100, 90, 80, 80, 80]);

        // Stepping from an intermediate wheel zoom snaps to the next step.
        assert_eq!(step(115, ZoomAction::In), 125);
        assert_eq!(step(115, ZoomAction::Out), 110);
        assert_eq!(step(175, ZoomAction::Reset), 100);
    }

    #[test]
    fn shortcuts_match_ctrl_plus_minus_zero_and_ignore_alt_or_repeat() {
        assert_eq!(
            shortcut_action(0xBB, true, false, false, false, false),
            Some(ZoomAction::In)
        );
        assert_eq!(
            shortcut_action(0xBB, true, false, true, false, false),
            Some(ZoomAction::In)
        );
        assert_eq!(
            shortcut_action(0x6B, true, false, false, false, false),
            Some(ZoomAction::In)
        );
        assert_eq!(
            shortcut_action(0xBD, true, false, false, false, false),
            Some(ZoomAction::Out)
        );
        assert_eq!(
            shortcut_action(0x6D, true, false, false, false, false),
            Some(ZoomAction::Out)
        );
        assert_eq!(
            shortcut_action(0x30, true, false, false, false, false),
            Some(ZoomAction::Reset)
        );
        assert_eq!(
            shortcut_action(0x60, true, false, false, false, false),
            Some(ZoomAction::Reset)
        );

        // Repeat, AltGr, Win, or missing Ctrl must not trigger zoom.
        assert_eq!(shortcut_action(0xBB, true, false, false, false, true), None);
        assert_eq!(shortcut_action(0xBB, true, true, false, false, false), None);
        assert_eq!(
            shortcut_action(0xBB, false, false, false, false, false),
            None
        );
        assert_eq!(shortcut_action(0x30, true, false, true, false, false), None);
    }

    #[test]
    fn caption_reserve_covers_native_buttons_across_zoom_and_dpi() {
        assert_eq!(caption_reserve_css(100, 1.0), 138);
        assert_eq!(caption_reserve_css(80, 1.0), 173);
        assert_eq!(caption_reserve_css(150, 1.0), 92);
        assert_eq!(caption_reserve_css(200, 1.0), 69);
        // At 125% DPI, 3 * round(46 * 1.25) = 174 physical px -> 139.2 CSS px -> 140 CSS px.
        assert_eq!(caption_reserve_css(100, 1.25), 140);
        assert_eq!(caption_reserve_css(80, 1.5), 173);
    }
}
