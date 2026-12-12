//! Where the window opens and stays (rc.3 F-15, F-16).
//!
//! F-15: the restored rectangle and the maximised state are saved in
//! desktop.json when Noise hides to the tray or quits, and put back at the
//! next start when the rectangle's top edge is still on a connected
//! monitor; otherwise the window opens where it always did. The rectangle
//! is kept in screen coordinates (`WINDOWPLACEMENT` has workspace ones,
//! which shift with the taskbar), and fitted into the monitor's work area
//! when that monitor got smaller.
//!
//! F-16: a move to a monitor with another DPI scales the window by the DPI
//! ratio (Windows' suggested rectangle, which tao follows), which can make it
//! larger than the new monitor. After the DPI change the visible window is
//! fitted into that monitor's work area: shrunk at once, moved back inside
//! once a drag ends (moving it during the drag would fight the cursor).
//!
//! Event-loop thread only.

use std::cell::Cell;

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromRect,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowPlacement, GetWindowRect, IsIconic, IsZoomed, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED,
    SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SetWindowPlacement, SetWindowPos,
    WINDOWPLACEMENT, WINDOWPLACEMENT_FLAGS, WPF_RESTORETOMAXIMIZED,
};

use super::host_state::Bounds;

/// The window's restored rectangle (screen coordinates) and whether it
/// was maximised.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Placement {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub maximized: bool,
}

/// The smallest rectangle worth restoring, in physical pixels.
const MIN_SIZE: (i32, i32) = (320, 240);
/// How much of the top edge must be on a monitor's work area to grab it.
const GRAB: i32 = 120;

/// Whether `rect` is a sane size and its top edge (the caption) lies on
/// `work` far enough to be grabbed.
fn reachable(rect: Bounds, work: Bounds) -> bool {
    let (w, h) = (rect.2 - rect.0, rect.3 - rect.1);
    if w < MIN_SIZE.0 || h < MIN_SIZE.1 || w > 32_000 || h > 32_000 {
        return false;
    }
    let top_inside = rect.1 >= work.1 && rect.1 < work.3 - 24;
    let overlap = rect.2.min(work.2) - rect.0.max(work.0);
    top_inside && overlap >= GRAB.min(w)
}

/// `frame` (the visible window) fitted into `work`: no larger than it, and
/// when `move_inside`, moved so all of it is inside.
fn fit(frame: Bounds, work: Bounds, move_inside: bool) -> Bounds {
    let w = (frame.2 - frame.0).min(work.2 - work.0);
    let h = (frame.3 - frame.1).min(work.3 - work.1);
    let (mut x, mut y) = (frame.0, frame.1);
    if move_inside {
        x = x.clamp(work.0, work.2 - w);
        y = y.clamp(work.1, work.3 - h);
    }
    (x, y, x + w, y + h)
}

/// The invisible resize borders (left, right, bottom) a restored window
/// rectangle may hang outside the work area by (a window snapped to an edge).
const BORDER_SLACK: i32 = 8;

/// `rect` moved by `(dx, dy)`.
fn offset(rect: Bounds, (dx, dy): (i32, i32)) -> Bounds {
    (rect.0 + dx, rect.1 + dy, rect.2 + dx, rect.3 + dy)
}

/// Workspace coordinates are relative to the window's monitor's work area:
/// screen = workspace + (work origin - monitor origin) of that monitor.
fn workspace_offset(work: Bounds, monitor: Bounds) -> (i32, i32) {
    (work.0 - monitor.0, work.1 - monitor.1)
}

/// The saved (screen) rectangle to put back on a monitor with work area
/// `work`: None when it cannot be grabbed there, else fitted into it (a
/// monitor that got smaller), the resize borders allowed to hang over.
fn restorable(rect: Bounds, work: Bounds) -> Option<Bounds> {
    if !reachable(rect, work) {
        return None;
    }
    // The top has no invisible border: the caption stays on the work area.
    let roomy = (work.0 - BORDER_SLACK, work.1, work.2 + BORDER_SLACK, work.3 + BORDER_SLACK);
    Some(fit(rect, roomy, true))
}

fn bounds(r: RECT) -> Bounds {
    (r.left, r.top, r.right, r.bottom)
}

/// The work area and the whole area of the monitor `rect` is on.
fn monitor_near(rect: &RECT, nearest: bool) -> Option<(Bounds, Bounds)> {
    let flag = if nearest { MONITOR_DEFAULTTONEAREST } else { MONITOR_DEFAULTTONULL };
    // SAFETY: monitor queries into a size-initialised MONITORINFO.
    unsafe {
        let monitor = MonitorFromRect(rect, flag);
        if monitor.is_invalid() {
            return None;
        }
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        GetMonitorInfoW(monitor, &mut info).as_bool().then(|| (bounds(info.rcWork), bounds(info.rcMonitor)))
    }
}

fn work_area_near(rect: &RECT, nearest: bool) -> Option<Bounds> {
    monitor_near(rect, nearest).map(|(work, _)| work)
}

/// The window's placement now, for desktop.json. `None` while fullscreen
/// (the placement then is the fullscreen one) or when Windows has none.
pub fn capture(hwnd: HWND) -> Option<Placement> {
    if super::fullscreen::active() {
        return None;
    }
    let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    // SAFETY: a query on our own window into a size-initialised struct.
    unsafe { GetWindowPlacement(hwnd, &mut wp).ok()? };
    // Workspace to screen coordinates, by the monitor the window is on.
    let workspace = bounds(wp.rcNormalPosition);
    let shift = monitor_near(&wp.rcNormalPosition, true).map_or((0, 0), |(work, mon)| workspace_offset(work, mon));
    let r = offset(workspace, shift);
    let maximized = wp.showCmd == SW_SHOWMAXIMIZED.0 as u32
        || (wp.showCmd == SW_SHOWMINIMIZED.0 as u32 && wp.flags.contains(WPF_RESTORETOMAXIMIZED))
        // SAFETY: a query on our own window.
        || unsafe { IsZoomed(hwnd).as_bool() };
    Some(Placement { left: r.0, top: r.1, right: r.2, bottom: r.3, maximized })
}

/// Put the saved restored rectangle back when it is still reachable.
/// Returns whether to maximise (left to the caller, through tao, so tao's
/// own state follows).
pub fn restore(hwnd: HWND, saved: &Placement) -> bool {
    let rect = RECT { left: saved.left, top: saved.top, right: saved.right, bottom: saved.bottom };
    let Some((work, monitor)) = monitor_near(&rect, false) else { return false };
    let Some(screen) = restorable(bounds(rect), work) else { return false };
    // Back to workspace coordinates for SetWindowPlacement.
    let (dx, dy) = workspace_offset(work, monitor);
    let (l, t, r, b) = offset(screen, (-dx, -dy));
    let rect = RECT { left: l, top: t, right: r, bottom: b };
    let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    // SAFETY: our own window; the placement is size-initialised.
    unsafe {
        if GetWindowPlacement(hwnd, &mut wp).is_err() {
            return false;
        }
        wp.flags = WINDOWPLACEMENT_FLAGS(0);
        wp.showCmd = SW_SHOWNORMAL.0 as u32;
        wp.rcNormalPosition = rect;
        if SetWindowPlacement(hwnd, &wp).is_err() {
            return false;
        }
    }
    saved.maximized
}

thread_local! {
    static IN_MOVE: Cell<bool> = const { Cell::new(false) };
    static DPI_MOVED: Cell<bool> = const { Cell::new(false) };
}

/// A drag or resize started (`WM_ENTERSIZEMOVE`).
pub fn move_started() {
    IN_MOVE.set(true);
}

/// It ended (`WM_EXITSIZEMOVE`): a window whose DPI changed during it is
/// moved inside its monitor's work area.
pub fn move_ended(hwnd: HWND) {
    IN_MOVE.set(false);
    if DPI_MOVED.replace(false) {
        fit_to_monitor(hwnd, true);
    }
}

/// After tao handled `WM_DPICHANGED`.
pub fn dpi_changed(hwnd: HWND) {
    let dragging = IN_MOVE.get();
    if dragging {
        DPI_MOVED.set(true);
    }
    fit_to_monitor(hwnd, !dragging);
}

fn fit_to_monitor(hwnd: HWND, move_inside: bool) {
    // SAFETY: queries and a move on our own top-level window.
    unsafe {
        if super::fullscreen::active() || IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return;
        }
        let mut window = RECT::default();
        if GetWindowRect(hwnd, &mut window).is_err() {
            return;
        }
        // The visible frame; the window rectangle also holds the invisible
        // resize borders, which may hang outside.
        let mut frame = window;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut frame as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        );
        let Some(work) = work_area_near(&window, true) else { return };
        let visible = bounds(frame);
        let target = fit(visible, work, move_inside);
        if target == visible {
            return;
        }
        let inset = (frame.left - window.left, frame.top - window.top, window.right - frame.right, window.bottom - frame.bottom);
        let (l, t, r, b) = (target.0 - inset.0, target.1 - inset.1, target.2 + inset.2, target.3 + inset.3);
        let _ = SetWindowPos(hwnd, None, l, t, r - l, b - t, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIMARY: Bounds = (0, 0, 2560, 1400);
    const PORTRAIT: Bounds = (-2160, -791, 0, 3001);

    #[test]
    fn a_saved_window_is_restored_only_where_it_can_be_grabbed() {
        assert!(reachable((320, 320, 1888, 1367), PRIMARY));
        assert!(reachable((-1900, 100, -200, 1200), PORTRAIT));
        assert!(!reachable((3000, 100, 4000, 900), PRIMARY), "off to the right");
        assert!(!reachable((100, -400, 1200, 300), PRIMARY), "caption above the screen");
        assert!(!reachable((2500, 100, 3500, 900), PRIMARY), "60 px left on screen");
        assert!(!reachable((10, 10, 200, 100), PRIMARY), "too small");
    }

    /// Review finding (F-15): workspace and screen coordinates differ by the
    /// work area's offset on the window's monitor (a taskbar at the top or
    /// left), and a rectangle saved on a larger monitor is fitted into it.
    #[test]
    fn placement_is_kept_in_screen_coordinates_and_fitted() {
        // Taskbar on the left (64 px) and top (40 px) of the primary monitor.
        let monitor = (0, 0, 2560, 1440);
        let work = (64, 40, 2560, 1440);
        let shift = workspace_offset(work, monitor);
        assert_eq!(shift, (64, 40));
        let workspace = (100, 100, 1300, 900);
        let screen = offset(workspace, shift);
        assert_eq!(screen, (164, 140, 1364, 940));
        assert_eq!(offset(screen, (-shift.0, -shift.1)), workspace);
        // A taskbar at the bottom changes nothing.
        assert_eq!(workspace_offset((0, 0, 2560, 1400), monitor), (0, 0));
        // Saved on a 2560×1440 monitor, now 1920×1040: shrunk and moved in.
        let small = (0, 0, 1920, 1040);
        assert_eq!(restorable((200, 100, 2400, 1400), small), Some((-8, 0, 1928, 1048)));
        // A window that fits is left as it was, borders over the edge too.
        assert_eq!(restorable((-7, 0, 967, 1047), small), Some((-7, 0, 967, 1047)));
        assert_eq!(restorable((3000, 100, 4000, 900), small), None);
    }

    /// The case seen: 1864×1247 moved from 125 % to the 150 % portrait
    /// monitor became 2237×1496 and hung 77 px over its edge.
    #[test]
    fn a_window_scaled_by_a_dpi_move_fits_its_new_monitor() {
        let scaled = (-2160, 0, 77, 1496);
        assert_eq!(fit(scaled, PORTRAIT, true), (-2160, 0, 0, 1496));
        // During a drag only the size changes.
        let wide = (-2300, 0, 100, 1496);
        assert_eq!(fit(wide, PORTRAIT, false), (-2300, 0, -140, 1496));
        // A window that already fits is left alone.
        assert_eq!(fit((100, 100, 900, 700), PRIMARY, true), (100, 100, 900, 700));
    }
}
