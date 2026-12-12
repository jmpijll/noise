//! Native borderless fullscreen for the host window (tao's own fullscreen
//! saves the placement after changing the frame and without a valid
//! `WINDOWPLACEMENT` length, so it does not restore reliably).
//!
//! Enter: capture the monitor, a size-initialised `WINDOWPLACEMENT` and the
//! style bits first (any failure changes nothing), leave the maximised state
//! without touching the saved placement, drop the caption and sizing border,
//! and fill the monitor so the client area covers it exactly. The actual
//! window rectangle and `IsWindowArranged` are saved too: Win32 reports a
//! snapped window as restored, with a restore target that is not where it
//! was. Exit: put the saved frame bits back, then `host_state::exit_plan`:
//! `SetWindowPlacement` (maximised as it was; minimised if minimised now,
//! restoring to the size it had), then for a restored or snapped window the
//! saved rectangle, with `SWP_FRAMECHANGED`. Every restore target is
//! checked against the monitors connected now and moved onto the nearest
//! one when it is no longer reachable (its monitor can be disconnected
//! during fullscreen), and sized for the DPI change the move brings. The pure parts are in
//! `host_state`.
//!
//! Event-loop thread only.

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CreateRectRgn, DeleteObject, EnumDisplayMonitors, GetMonitorInfoW, HDC,
    HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, MonitorFromWindow,
    SetWindowRgn,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GWL_STYLE, GetClientRect, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect,
    IsIconic, IsZoomed, SET_WINDOW_POS_FLAGS, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPlacement, SetWindowPos,
    WINDOWPLACEMENT, WINDOWPLACEMENT_FLAGS,
};

use super::host_state::{self, Bounds, Display, SW_SHOWNORMAL, SavedPlacement};

struct Saved {
    placement: WINDOWPLACEMENT,
    /// The pure view of `placement` plus the actual rectangle.
    plan: SavedPlacement,
    style: u32,
    exstyle: u32,
}

thread_local! {
    static SAVED: RefCell<Option<Saved>> = const { RefCell::new(None) };
    /// The window region last applied (window coordinates).
    static REGION: Cell<Option<Bounds>> = const { Cell::new(None) };
}

fn rect(b: Bounds) -> RECT {
    RECT { left: b.0, top: b.1, right: b.2, bottom: b.3 }
}

/// `IsWindowArranged` (snapped), resolved from user32 at run time: older
/// Windows builds do not have it (then a rectangle that differs from the
/// restore target still counts, see `host_state::exit_plan`).
fn is_arranged(hwnd: HWND) -> bool {
    type IsWindowArranged = unsafe extern "system" fn(HWND) -> windows::core::BOOL;
    // SAFETY: user32 is loaded in every GUI process; the export, when
    // present, has exactly this signature.
    unsafe {
        let Ok(user32) = GetModuleHandleW(windows::core::w!("user32.dll")) else { return false };
        let Some(proc) = GetProcAddress(user32, windows::core::s!("IsWindowArranged")) else { return false };
        let is_arranged: IsWindowArranged = std::mem::transmute(proc);
        is_arranged(hwnd).as_bool()
    }
}

const FLAGS: SET_WINDOW_POS_FLAGS =
    SET_WINDOW_POS_FLAGS(SWP_NOZORDER.0 | SWP_NOACTIVATE.0 | SWP_NOOWNERZORDER.0);

fn bounds(r: RECT) -> Bounds {
    (r.left, r.top, r.right, r.bottom)
}

/// The monitor the window is on now (nearest if it straddles or its
/// monitor went away).
fn monitor_bounds(hwnd: HWND) -> windows::core::Result<Bounds> {
    monitor_info(hwnd).map(|info| bounds(info.rcMonitor))
}

fn monitor_info(hwnd: HWND) -> windows::core::Result<MONITORINFO> {
    // SAFETY: queries on our own window; MONITORINFO is size-initialised.
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return Err(windows::core::Error::from_thread());
        }
        Ok(info)
    }
}

/// The monitors connected now: bounds, work area, effective DPI.
fn displays() -> Vec<Display> {
    unsafe extern "system" fn add(monitor: HMONITOR, _dc: HDC, _rect: *mut RECT, data: LPARAM) -> windows::core::BOOL {
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        // SAFETY: `data` is the `Vec` passed below, alive for the call.
        unsafe {
            if GetMonitorInfoW(monitor, &mut info).as_bool() {
                let (mut x, mut y) = (0u32, 0u32);
                let dpi = match GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) {
                    Ok(()) => x,
                    Err(_) => 0,
                };
                (*(data.0 as *mut Vec<Display>)).push(Display {
                    monitor: bounds(info.rcMonitor),
                    work: bounds(info.rcWork),
                    dpi,
                });
            }
        }
        true.into()
    }
    let mut found: Vec<Display> = Vec::new();
    // SAFETY: the callback runs synchronously, before `found` goes away.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(add), LPARAM(&mut found as *mut Vec<Display> as isize));
    }
    found
}

/// The work area's offset from the monitor's corner for the monitor
/// nearest `rect`.
fn workspace_offset_at(rect: &RECT) -> (i32, i32) {
    // SAFETY: a query; MONITORINFO is size-initialised.
    unsafe {
        let monitor = MonitorFromRect(rect, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return (0, 0);
        }
        (info.rcWork.left - info.rcMonitor.left, info.rcWork.top - info.rcMonitor.top)
    }
}

/// The window and client rectangles in screen coordinates.
fn frame(hwnd: HWND) -> windows::core::Result<(Bounds, Bounds)> {
    // SAFETY: queries on our own window into stack out-params.
    unsafe {
        let mut window = RECT::default();
        GetWindowRect(hwnd, &mut window)?;
        let mut client = RECT::default();
        GetClientRect(hwnd, &mut client)?;
        let mut origin = POINT::default();
        if !ClientToScreen(hwnd, &mut origin).as_bool() {
            return Err(windows::core::Error::from_thread());
        }
        let client = (origin.x, origin.y, origin.x + client.right, origin.y + client.bottom);
        Ok((bounds(window), client))
    }
}

/// Place the window so its client area covers its monitor exactly (after a
/// frame change, a DPI change or a monitor change), and clip the window to
/// its client area. No-op when it already fits.
pub fn fit(hwnd: HWND, extra: SET_WINDOW_POS_FLAGS) -> windows::core::Result<()> {
    let monitor = monitor_bounds(hwnd)?;
    let (window, client) = frame(hwnd)?;
    let target = host_state::cover(monitor, window, client);
    if target != window || extra.0 != 0 {
        let (l, t, r, b) = target;
        // SAFETY: moving our own window.
        unsafe { SetWindowPos(hwnd, None, l, t, r - l, b - t, FLAGS | extra)? };
    }
    let (window, client) = frame(hwnd)?;
    let wanted = host_state::client_region(window, client);
    if REGION.get() == Some(wanted) {
        return Ok(());
    }
    let (l, t, r, b) = wanted;
    // SAFETY: the system owns the region once SetWindowRgn succeeds; on
    // failure it is ours to delete.
    unsafe {
        let region = CreateRectRgn(l, t, r, b);
        if region.is_invalid() {
            return Err(windows::core::Error::from_thread());
        }
        if SetWindowRgn(hwnd, Some(region), true) == 0 {
            let _ = DeleteObject(region.into());
            return Err(windows::core::Error::from_thread());
        }
    }
    REGION.set(Some(wanted));
    Ok(())
}

pub fn active() -> bool {
    SAVED.with(|s| s.borrow().is_some())
}

/// Enter borderless fullscreen on the window's monitor.
pub fn enter(hwnd: HWND) -> windows::core::Result<()> {
    if active() {
        return Ok(());
    }
    // SAFETY: a query on our own window.
    if unsafe { IsIconic(hwnd).as_bool() } {
        return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL));
    }
    // SAFETY: plain window queries and updates on our own top-level window.
    unsafe {
        // 1. Capture everything first; nothing has changed if this fails.
        let monitor = monitor_info(hwnd)?;
        let mut placement =
            WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        GetWindowPlacement(hwnd, &mut placement)?;
        let mut actual = RECT::default();
        GetWindowRect(hwnd, &mut actual)?;
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let exstyle = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if style == 0 {
            return Err(windows::core::Error::from_thread());
        }
        let plan = SavedPlacement {
            show: placement.showCmd,
            flags: placement.flags.0,
            normal: bounds(placement.rcNormalPosition),
            rect: bounds(actual),
            arranged: is_arranged(hwnd),
            workspace_offset: (
                monitor.rcWork.left - monitor.rcMonitor.left,
                monitor.rcWork.top - monitor.rcMonitor.top,
            ),
            // The workspace rectangle read as screen coordinates picks its
            // monitor (the offset is at most a taskbar's size).
            normal_offset: workspace_offset_at(&placement.rcNormalPosition),
            dpi: GetDpiForWindow(hwnd),
        };
        REGION.set(None);
        SAVED.with(|s| *s.borrow_mut() = Some(Saved { placement, plan, style, exstyle }));
        // 2. Leave the maximised state (a maximised frameless window keeps
        // the taskbar uncovered) without changing the saved placement.
        if IsZoomed(hwnd).as_bool() {
            let mut normal = placement;
            normal.showCmd = SW_SHOWNORMAL;
            normal.flags = WINDOWPLACEMENT_FLAGS(0);
            let _ = SetWindowPlacement(hwnd, &normal);
        }
        // 3. Fullscreen frame, then cover the monitor.
        let (fs, fx) = host_state::fullscreen_styles(style, exstyle);
        SetWindowLongPtrW(hwnd, GWL_STYLE, fs as isize);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, fx as isize);
        let result = fit(hwnd, SWP_FRAMECHANGED).and_then(|()| fit(hwnd, SET_WINDOW_POS_FLAGS(0)));
        if result.is_err() {
            exit(hwnd, false);
        }
        result
    }
}

/// Fullscreen again after something else rewrote the frame (tao rewrites
/// the whole window style whenever one of its flags changes, for example
/// on show from the tray), then fit. No-op when not fullscreen.
pub fn reassert(hwnd: HWND) -> windows::core::Result<()> {
    if !active() {
        return Ok(());
    }
    // SAFETY: style query and update on our own top-level window.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            return Ok(());
        }
        let current = (GetWindowLongPtrW(hwnd, GWL_STYLE) as u32, GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        let (fs, fx) = host_state::fullscreen_styles(current.0, current.1);
        if (fs, fx) != current {
            SetWindowLongPtrW(hwnd, GWL_STYLE, fs as isize);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, fx as isize);
            fit(hwnd, SWP_FRAMECHANGED)?;
        }
    }
    fit(hwnd, SET_WINDOW_POS_FLAGS(0))
}

/// Leave fullscreen: saved frame, then saved placement (minimised if
/// `minimized`). No-op when not fullscreen.
pub fn exit(hwnd: HWND, minimized: bool) {
    let Some(saved) = SAVED.with(|s| s.borrow_mut().take()) else { return };
    // SAFETY: plain window queries and updates on our own top-level window.
    unsafe {
        // The whole window again (shadow and sizing border).
        SetWindowRgn(hwnd, None, false);
        REGION.set(None);
        let current = (GetWindowLongPtrW(hwnd, GWL_STYLE) as u32, GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        let (style, exstyle) = host_state::restored_styles(current, (saved.style, saved.exstyle));
        SetWindowLongPtrW(hwnd, GWL_STYLE, style as isize);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, exstyle as isize);
        let plan = host_state::exit_plan(&saved.plan, minimized, &displays(), GetDpiForWindow(hwnd));
        let mut placement = saved.placement;
        placement.showCmd = plan.show;
        placement.flags = WINDOWPLACEMENT_FLAGS(plan.flags);
        placement.rcNormalPosition = rect(plan.normal);
        let _ = SetWindowPlacement(hwnd, &placement);
        match plan.then_rect {
            // Snapped, still on a connected monitor: back to where it
            // actually was.
            Some((l, t, r, b)) => {
                let _ = SetWindowPos(hwnd, None, l, t, r - l, b - t, FLAGS | SWP_FRAMECHANGED);
            }
            None => {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    FLAGS | SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED,
                );
            }
        }
    }
}
