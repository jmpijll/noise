//! The Windows app's host window state, as one small pure state machine.
//!
//! It records what was asked for (the page's custom chrome and element
//! fullscreen; the user's minimise, hide-to-tray and show) and what is
//! applied to the native window (frame, fullscreen, caption windows), and
//! `step` returns the native steps (`Effect`s) that bring the two together,
//! in order. `mod.rs` performs them; the two that can fail report back
//! (`CaptionsCreated`, `FullscreenEntered`).
//!
//! Rules:
//! - The caption windows are created on first need, hidden, and shown only
//!   while the frame is custom, the window is not fullscreen and the page
//!   still wants custom chrome. A failed creation keeps the native titlebar.
//! - Fullscreen belongs to the host window, not to the caption windows.
//!   While it lasts, frame changes (custom chrome on or off) wait and are
//!   applied on exit; the caption windows stay hidden.
//! - Fullscreen survives minimise and hide-to-tray: the window comes back
//!   fullscreen. A fullscreen exit that arrives while the window is
//!   minimised is applied at once and the window stays minimised (it will
//!   restore to its pre-fullscreen placement); one that arrives while it is
//!   hidden in the tray waits until it is shown, so the user's choice to hide
//!   it is kept. Fullscreen is entered only while the window is shown.
//!
//! Also here: the pure parts of native fullscreen (style bits, the restore
//! command, the rectangle that puts the client area on the monitor).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visibility {
    Shown,
    Minimized,
    /// Hidden to the tray (the user's choice; only Show brings it back).
    Hidden,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Captions {
    Absent,
    Failed,
    Hidden,
    Shown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The page asked for custom chrome (`captionStyle`), or dropped it.
    CustomChrome(bool),
    /// A navigation started or a new document committed: the native titlebar
    /// returns until the new page asks.
    Navigation,
    /// The page's element fullscreen state (WebView2).
    FullscreenElement(bool),
    Minimized,
    Shown,
    Hidden,
    /// Reply to `Effect::CreateCaptions`.
    CaptionsCreated(bool),
    /// Reply to `Effect::EnterFullscreen`.
    FullscreenEntered(bool),
    /// What Win32 shows now (see `Host::observed`): the window can be shown,
    /// hidden or restored outside the app's own calls.
    Observed(Visibility),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Create the caption windows, hidden; reply `CaptionsCreated`.
    CreateCaptions,
    ShowCaptions,
    HideCaptions,
    /// Native titlebar off (`true`: custom frame) or back on (`false`).
    CustomFrame(bool),
    /// Save the placement and fill the monitor; reply `FullscreenEntered`.
    EnterFullscreen,
    /// Restore the saved frame and placement; `minimized`: stay minimised.
    ExitFullscreen { minimized: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Host {
    pub visibility: Visibility,
    custom_wanted: bool,
    fullscreen_wanted: bool,
    /// Entering failed for the current request; a new request retries.
    fullscreen_failed: bool,
    /// Applied: the native titlebar is off.
    custom_frame: bool,
    /// Applied: the window fills its monitor.
    fullscreen: bool,
    captions: Captions,
}

impl Default for Host {
    fn default() -> Self {
        Self {
            visibility: Visibility::Shown,
            custom_wanted: false,
            fullscreen_wanted: false,
            fullscreen_failed: false,
            custom_frame: false,
            fullscreen: false,
            captions: Captions::Absent,
        }
    }
}

impl Host {
    /// Applied: the window fills its monitor (refit it after moves and DPI
    /// changes).
    pub fn fullscreen(&self) -> bool {
        self.fullscreen
    }

    /// The page's custom chrome is accepted (now or once fullscreen ends).
    pub fn custom_accepted(&self) -> bool {
        self.custom_wanted && matches!(self.captions, Captions::Hidden | Captions::Shown)
    }

    /// The event that brings the machine in line with the visibility Win32
    /// reports now, if it differs. `mod.rs` feeds it before anything else,
    /// so fullscreen steps are never decided on a stale visibility.
    pub fn observed(&self, visible: bool, iconic: bool) -> Option<Event> {
        let now = match (visible, iconic) {
            (false, _) => Visibility::Hidden,
            (true, true) => Visibility::Minimized,
            (true, false) => Visibility::Shown,
        };
        (now != self.visibility).then_some(Event::Observed(now))
    }

    pub fn step(&mut self, event: Event) -> Vec<Effect> {
        match event {
            Event::CustomChrome(on) => self.custom_wanted = on,
            Event::Navigation => self.custom_wanted = false,
            Event::FullscreenElement(on) => {
                self.fullscreen_wanted = on;
                self.fullscreen_failed = false;
            }
            // Hidden stays hidden: minimising a hidden window changes nothing.
            Event::Minimized if self.visibility == Visibility::Shown => {
                self.visibility = Visibility::Minimized;
            }
            Event::Minimized => {}
            Event::Shown => self.visibility = Visibility::Shown,
            Event::Hidden => self.visibility = Visibility::Hidden,
            Event::CaptionsCreated(ok) => {
                self.captions = if ok { Captions::Hidden } else { Captions::Failed };
            }
            Event::FullscreenEntered(ok) => {
                self.fullscreen = ok;
                self.fullscreen_failed = !ok;
            }
            Event::Observed(visibility) => self.visibility = visibility,
        }
        self.reconcile()
    }

    fn reconcile(&mut self) -> Vec<Effect> {
        let mut out = Vec::new();
        // Enter fullscreen (only while shown), the caption windows first out
        // of the way. The rest follows the `FullscreenEntered` reply.
        if self.fullscreen_wanted
            && !self.fullscreen
            && !self.fullscreen_failed
            && self.visibility == Visibility::Shown
        {
            self.hide_captions(&mut out);
            out.push(Effect::EnterFullscreen);
            return out;
        }
        // Leave fullscreen, except while hidden in the tray.
        if !self.fullscreen_wanted && self.fullscreen && self.visibility != Visibility::Hidden {
            out.push(Effect::ExitFullscreen { minimized: self.visibility == Visibility::Minimized });
            self.fullscreen = false;
        }
        // Caption windows on first need, hidden; the rest follows the reply.
        if self.custom_wanted && self.captions == Captions::Absent {
            out.push(Effect::CreateCaptions);
            return out;
        }
        // The frame follows the page, but not during fullscreen.
        let frame = self.custom_accepted();
        if !self.fullscreen && frame != self.custom_frame {
            if !frame {
                self.hide_captions(&mut out);
            }
            out.push(Effect::CustomFrame(frame));
            self.custom_frame = frame;
        }
        let show = self.custom_frame && self.custom_wanted && !self.fullscreen;
        match (show, self.captions) {
            (true, Captions::Hidden) => {
                out.push(Effect::ShowCaptions);
                self.captions = Captions::Shown;
            }
            (false, Captions::Shown) => self.hide_captions(&mut out),
            _ => {}
        }
        out
    }

    fn hide_captions(&mut self, out: &mut Vec<Effect>) {
        if self.captions == Captions::Shown {
            out.push(Effect::HideCaptions);
            self.captions = Captions::Hidden;
        }
    }
}

// ---- Native fullscreen, pure parts -----------------------------------------

/// Window style bits for the frame (`WS_CAPTION`, `WS_THICKFRAME`,
/// `WS_SYSMENU`, `WS_MINIMIZEBOX`, `WS_MAXIMIZEBOX`).
pub const WS_CAPTION: u32 = 0x00C0_0000;
pub const WS_THICKFRAME: u32 = 0x0004_0000;
pub const WS_SYSMENU: u32 = 0x0008_0000;
pub const WS_MINIMIZEBOX: u32 = 0x0002_0000;
pub const WS_MAXIMIZEBOX: u32 = 0x0001_0000;
const FRAME_STYLE: u32 = WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX;
/// Extended style edges (`WS_EX_DLGMODALFRAME`, `WS_EX_WINDOWEDGE`,
/// `WS_EX_CLIENTEDGE`, `WS_EX_STATICEDGE`).
const FRAME_EXSTYLE: u32 = 0x0000_0001 | 0x0000_0100 | 0x0000_0200 | 0x0002_0000;

/// Fullscreen frame: no caption, no sizing border and no Maximise (the
/// system menu, a caption double-click and Win+Up cannot maximise it out of
/// fullscreen); the system menu and Minimise stay; other bits are kept.
pub fn fullscreen_styles(style: u32, exstyle: u32) -> (u32, u32) {
    (style & !(WS_CAPTION | WS_THICKFRAME | WS_MAXIMIZEBOX), exstyle & !FRAME_EXSTYLE)
}

/// The window region that keeps only the client area (window coordinates):
/// a frameless window's invisible sizing border would otherwise reach onto
/// the next monitor and still resize the window there.
pub fn client_region(window: Bounds, client: Bounds) -> Bounds {
    (client.0 - window.0, client.1 - window.1, client.2 - window.0, client.3 - window.1)
}

/// Back from fullscreen: the saved frame bits over the current state bits
/// (visible, minimised, maximised are left to `SetWindowPlacement`).
pub fn restored_styles(current: (u32, u32), saved: (u32, u32)) -> (u32, u32) {
    (
        (current.0 & !FRAME_STYLE) | (saved.0 & FRAME_STYLE),
        (current.1 & !FRAME_EXSTYLE) | (saved.1 & FRAME_EXSTYLE),
    )
}

pub const SW_SHOWNORMAL: u32 = 1;
pub const SW_SHOWMAXIMIZED: u32 = 3;
pub const SW_SHOWMINNOACTIVE: u32 = 7;
pub const WPF_RESTORETOMAXIMIZED: u32 = 0x0002;

/// The `showCmd` and `flags` for restoring a saved placement: maximised or
/// restored as it was, or minimised (restoring to that state later) if the
/// window is minimised now.
pub fn exit_show(saved_show: u32, saved_flags: u32, minimized_now: bool) -> (u32, u32) {
    let maximized = saved_show == SW_SHOWMAXIMIZED;
    match (minimized_now, maximized) {
        (true, true) => (SW_SHOWMINNOACTIVE, saved_flags | WPF_RESTORETOMAXIMIZED),
        (true, false) => (SW_SHOWMINNOACTIVE, saved_flags & !WPF_RESTORETOMAXIMIZED),
        (false, true) => (SW_SHOWMAXIMIZED, saved_flags),
        (false, false) => (SW_SHOWNORMAL, saved_flags & !WPF_RESTORETOMAXIMIZED),
    }
}

/// A screen rectangle: left, top, right, bottom.
pub type Bounds = (i32, i32, i32, i32);

/// The window as it was before fullscreen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedPlacement {
    /// `WINDOWPLACEMENT.showCmd` and `.flags`.
    pub show: u32,
    pub flags: u32,
    /// `rcNormalPosition` (workspace coordinates): the restore target.
    pub normal: Bounds,
    /// `GetWindowRect` (screen coordinates): where it actually was. Differs
    /// from `normal` for a snapped (arranged) window, which Win32 reports as
    /// restored.
    pub rect: Bounds,
    /// `IsWindowArranged`, where the system has it.
    pub arranged: bool,
    /// Screen minus workspace coordinates on the window's monitor (the work
    /// area's offset from the monitor's corner, e.g. a taskbar at the top).
    pub workspace_offset: (i32, i32),
    /// The same on the monitor `normal` is on (Win32 converts a placement
    /// with the monitor its rectangle is on; usually the window's).
    pub normal_offset: (i32, i32),
    /// The window's DPI then (`GetDpiForWindow`).
    pub dpi: u32,
}

/// A monitor connected now (screen coordinates).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Display {
    pub monitor: Bounds,
    pub work: Bounds,
    /// Effective DPI (`GetDpiForMonitor`).
    pub dpi: u32,
}

impl Display {
    fn workspace_offset(&self) -> (i32, i32) {
        (self.work.0 - self.monitor.0, self.work.1 - self.monitor.1)
    }
}

/// How to put the window back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExitPlan {
    pub show: u32,
    pub flags: u32,
    /// `rcNormalPosition` to set (workspace coordinates).
    pub normal: Bounds,
    /// Then move the window to this screen rectangle (a snapped window).
    pub then_rect: Option<Bounds>,
}

fn to_workspace(rect: Bounds, offset: (i32, i32)) -> Bounds {
    (rect.0 - offset.0, rect.1 - offset.1, rect.2 - offset.0, rect.3 - offset.1)
}

fn to_screen(rect: Bounds, offset: (i32, i32)) -> Bounds {
    (rect.0 + offset.0, rect.1 + offset.1, rect.2 + offset.0, rect.3 + offset.1)
}

/// Height of the strip along a window's top edge that must be on a monitor
/// for the window to count as reachable (its title bar, to drag it back).
pub const TITLE_STRIP: i32 = 32;

fn overlap(a: Bounds, b: Bounds) -> i64 {
    let w = (a.2.min(b.2) - a.0.max(b.0)).max(0) as i64;
    let h = (a.3.min(b.3) - a.1.max(b.1)).max(0) as i64;
    w * h
}

/// Whether a window at `rect` (screen coordinates) can be seen and grabbed
/// on the monitors connected now (`work_areas`, screen coordinates; they do
/// not overlap): at least a quarter of it, and part of its top strip, on
/// them.
pub fn on_screen(rect: Bounds, work_areas: &[Bounds]) -> bool {
    let area = (rect.2 - rect.0).max(0) as i64 * (rect.3 - rect.1).max(0) as i64;
    if area == 0 {
        return false;
    }
    let strip = (rect.0, rect.1, rect.2, rect.3.min(rect.1 + TITLE_STRIP));
    let seen: i64 = work_areas.iter().map(|&w| overlap(rect, w)).sum();
    seen * 4 >= area && work_areas.iter().any(|&w| overlap(strip, w) > 0)
}

/// The display `rect` mostly lies on, else the one whose work area is
/// closest to it (displays with an empty work area do not count).
fn nearest(rect: Bounds, displays: &[Display]) -> Option<&Display> {
    let usable = |d: &&Display| d.work.2 > d.work.0 && d.work.3 > d.work.1;
    let gap = |w: Bounds| {
        let dx = (w.0 - rect.2).max(rect.0 - w.2).max(0) as i64;
        let dy = (w.1 - rect.3).max(rect.1 - w.3).max(0) as i64;
        dx * dx + dy * dy
    };
    let best_overlap = displays.iter().filter(usable).max_by_key(|d| overlap(rect, d.work))?;
    if overlap(rect, best_overlap.work) > 0 {
        return Some(best_overlap);
    }
    displays.iter().filter(usable).min_by_key(|d| gap(d.work))
}

fn scale(length: i32, to: u32, from: u32) -> i32 {
    if to == 0 || from == 0 || to == from {
        return length;
    }
    ((length as i64 * to as i64 + from as i64 / 2) / from as i64) as i32
}

/// Where a restore target (screen coordinates, `saved_dpi` pixels) should
/// end up, and on which display: unchanged while reachable (`on_screen`);
/// otherwise (its monitor was disconnected or rearranged during
/// fullscreen) moved into the nearest work area, keeping its size, scaled
/// for that monitor's DPI, where it fits and shrunk to the work area where
/// it does not. `None` without displays.
pub fn settle(rect: Bounds, saved_dpi: u32, displays: &[Display]) -> Option<(Bounds, Display)> {
    let display = *nearest(rect, displays)?;
    let works: Vec<Bounds> = displays.iter().map(|d| d.work).collect();
    if on_screen(rect, &works) {
        return Some((rect, display));
    }
    let work = display.work;
    let w = scale(rect.2 - rect.0, display.dpi, saved_dpi).min(work.2 - work.0).max(1);
    let h = scale(rect.3 - rect.1, display.dpi, saved_dpi).min(work.3 - work.1).max(1);
    // Not `clamp`: it panics on an empty work area.
    let left = rect.0.min(work.2 - w).max(work.0);
    let top = rect.1.min(work.3 - h).max(work.1);
    Some(((left, top, left + w, top + h), display))
}

/// The size to give a window now so that it has `rect`'s size once it
/// lands on a monitor at `target_dpi`: moving there from `current_dpi`
/// makes Windows and tao scale it by `target_dpi / current_dpi`
/// (WM_DPICHANGED). The top-left corner stays.
fn before_dpi_change(rect: Bounds, current_dpi: u32, target_dpi: u32) -> Bounds {
    let w = scale(rect.2 - rect.0, current_dpi, target_dpi);
    let h = scale(rect.3 - rect.1, current_dpi, target_dpi);
    (rect.0, rect.1, rect.0 + w, rect.1 + h)
}

/// Maximised: the saved placement (minimised now: minimised, restoring to
/// maximised). Restored or snapped: the placement keeps the restore target,
/// then the window goes back to its actual (snapped) rectangle; minimised
/// now: the actual rectangle, in workspace coordinates, becomes the restore
/// target, so it comes back at the size it had.
///
/// Every target is checked against the monitors connected now
/// (`displays`) and moved onto one when it is no longer reachable
/// (`settle`); the actual rectangle is used only while reachable as it is.
/// A target on a monitor whose DPI differs from the window's now
/// (`current_dpi`) is sized so that it is right after the DPI change.
pub fn exit_plan(
    saved: &SavedPlacement,
    minimized_now: bool,
    displays: &[Display],
    current_dpi: u32,
) -> ExitPlan {
    let (show, flags) = exit_show(saved.show, saved.flags, minimized_now);
    let normal_screen = to_screen(saved.normal, saved.normal_offset);
    // A restore target in workspace coordinates of the display it ends up
    // on, and that display's DPI. `from_dpi`: the window gets there by a
    // move from a monitor at that DPI (`None`: no move, as for the restore
    // target of a maximised window, used later on its own monitor).
    let target = |rect: Bounds, from_dpi: Option<u32>| match settle(rect, saved.dpi, displays) {
        Some((rect, display)) => {
            let rect = match from_dpi {
                Some(dpi) => before_dpi_change(rect, dpi, display.dpi),
                None => rect,
            };
            (to_workspace(rect, display.workspace_offset()), display.dpi)
        }
        None => (to_workspace(rect, saved.normal_offset), current_dpi),
    };
    if saved.show == SW_SHOWMAXIMIZED {
        return ExitPlan { show, flags, normal: target(normal_screen, None).0, then_rect: None };
    }
    let works: Vec<Bounds> = displays.iter().map(|d| d.work).collect();
    let actual = to_workspace(saved.rect, saved.workspace_offset);
    let moved = (saved.arranged || actual != saved.normal) && on_screen(saved.rect, &works);
    if minimized_now {
        // Restored later, from the monitor it is minimised on now.
        let from = if moved { saved.rect } else { normal_screen };
        return ExitPlan { show, flags, normal: target(from, Some(current_dpi)).0, then_rect: None };
    }
    // `SetWindowPlacement` shows it at the restore target first (a move
    // from the fullscreen monitor).
    let (normal, normal_dpi) = target(normal_screen, Some(current_dpi));
    if moved {
        // Snapped: then to the actual rect, a move from the restore
        // target's monitor. (The rect is reachable, so `settle` keeps it.)
        let rect = match settle(saved.rect, saved.dpi, displays) {
            Some((rect, display)) => before_dpi_change(rect, normal_dpi, display.dpi),
            None => saved.rect,
        };
        return ExitPlan { show, flags, normal, then_rect: Some(rect) };
    }
    ExitPlan { show, flags, normal, then_rect: None }
}

/// The window rectangle that puts the client area exactly on `monitor`,
/// given the window and client rectangles now (the frame around the client
/// may be invisible, as with tao's undecorated shadow border).
pub fn cover(monitor: Bounds, window: Bounds, client: Bounds) -> Bounds {
    let inset = (
        (client.0 - window.0).max(0),
        (client.1 - window.1).max(0),
        (window.2 - client.2).max(0),
        (window.3 - client.3).max(0),
    );
    (monitor.0 - inset.0, monitor.1 - inset.1, monitor.2 + inset.2, monitor.3 + inset.3)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Effect::*;

    fn custom_host() -> Host {
        let mut h = Host::default();
        assert_eq!(h.step(Event::CustomChrome(true)), vec![CreateCaptions]);
        assert_eq!(h.step(Event::CaptionsCreated(true)), vec![CustomFrame(true), ShowCaptions]);
        h
    }

    #[test]
    fn custom_chrome_creates_then_shows_the_captions() {
        let mut h = custom_host();
        assert!((h.captions == Captions::Shown) && h.custom_accepted());
        // A repeat (new colours) changes nothing native.
        assert_eq!(h.step(Event::CustomChrome(true)), vec![]);
        // A navigation brings the titlebar back; the next page asks again.
        assert_eq!(h.step(Event::Navigation), vec![HideCaptions, CustomFrame(false)]);
        assert_eq!(h.step(Event::CustomChrome(true)), vec![CustomFrame(true), ShowCaptions]);
    }

    #[test]
    fn failed_captions_keep_the_native_titlebar() {
        let mut h = Host::default();
        assert_eq!(h.step(Event::CustomChrome(true)), vec![CreateCaptions]);
        assert_eq!(h.step(Event::CaptionsCreated(false)), vec![]);
        assert!(!h.custom_accepted());
        assert_eq!(h.step(Event::CustomChrome(true)), vec![], "no retry loop");
    }

    #[test]
    fn fullscreen_hides_captions_and_defers_frame_changes() {
        let mut h = custom_host();
        assert_eq!(h.step(Event::FullscreenElement(true)), vec![HideCaptions, EnterFullscreen]);
        assert_eq!(h.step(Event::FullscreenEntered(true)), vec![]);
        assert!(h.fullscreen());
        // Restyles and even a navigation wait for the exit.
        assert_eq!(h.step(Event::CustomChrome(true)), vec![]);
        assert_eq!(h.step(Event::Navigation), vec![]);
        assert_eq!(h.step(Event::FullscreenElement(false)), vec![ExitFullscreen { minimized: false }, CustomFrame(false)]);
        // Same request kept during fullscreen: the captions come back on exit.
        let mut h = custom_host();
        h.step(Event::FullscreenElement(true));
        h.step(Event::FullscreenEntered(true));
        assert_eq!(h.step(Event::FullscreenElement(false)), vec![ExitFullscreen { minimized: false }, ShowCaptions]);
    }

    #[test]
    fn fullscreen_before_the_captions_exist() {
        // The element goes fullscreen before the page's first captionStyle:
        // the captions are created hidden and the frame waits for the exit.
        let mut h = Host::default();
        assert_eq!(h.step(Event::FullscreenElement(true)), vec![EnterFullscreen]);
        assert_eq!(h.step(Event::FullscreenEntered(true)), vec![]);
        assert_eq!(h.step(Event::CustomChrome(true)), vec![CreateCaptions]);
        assert_eq!(h.step(Event::CaptionsCreated(true)), vec![], "created hidden, frame deferred");
        assert!((h.captions != Captions::Shown) && h.custom_accepted());
        assert_eq!(
            h.step(Event::FullscreenElement(false)),
            vec![ExitFullscreen { minimized: false }, CustomFrame(true), ShowCaptions]
        );
    }

    #[test]
    fn a_failed_fullscreen_is_not_retried_until_asked_again() {
        let mut h = custom_host();
        assert_eq!(h.step(Event::FullscreenElement(true)), vec![HideCaptions, EnterFullscreen]);
        assert_eq!(h.step(Event::FullscreenEntered(false)), vec![ShowCaptions]);
        assert_eq!(h.step(Event::Minimized), vec![]);
        assert_eq!(h.step(Event::Shown), vec![]);
        assert_eq!(h.step(Event::FullscreenElement(false)), vec![]);
        assert_eq!(h.step(Event::FullscreenElement(true)), vec![HideCaptions, EnterFullscreen]);
    }

    #[test]
    fn minimise_and_tray_while_fullscreen() {
        // Minimised: fullscreen stays; an exit is applied, still minimised.
        let mut h = custom_host();
        h.step(Event::FullscreenElement(true));
        h.step(Event::FullscreenEntered(true));
        assert_eq!(h.step(Event::Minimized), vec![]);
        assert_eq!(h.step(Event::FullscreenElement(false)), vec![ExitFullscreen { minimized: true }, ShowCaptions]);
        assert_eq!(h.step(Event::Shown), vec![]);
        // Hidden to the tray: the exit waits until Show.
        let mut h = custom_host();
        h.step(Event::FullscreenElement(true));
        h.step(Event::FullscreenEntered(true));
        assert_eq!(h.step(Event::Hidden), vec![]);
        assert_eq!(h.step(Event::FullscreenElement(false)), vec![]);
        assert!(h.fullscreen(), "still fullscreen while hidden");
        assert_eq!(h.step(Event::Minimized), vec![], "a hidden window stays hidden");
        assert_eq!(h.visibility, Visibility::Hidden);
        assert_eq!(h.step(Event::Shown), vec![ExitFullscreen { minimized: false }, ShowCaptions]);
        // Fullscreen asked while minimised waits until shown.
        let mut h = Host::default();
        h.step(Event::Minimized);
        assert_eq!(h.step(Event::FullscreenElement(true)), vec![]);
        assert_eq!(h.step(Event::Shown), vec![EnterFullscreen]);
    }

    #[test]
    fn an_out_of_band_show_is_observed_before_fullscreen_steps() {
        // Tray, then a second launch shows the window outside the app's
        // calls, then close to tray, then the page leaves fullscreen.
        let mut h = custom_host();
        h.step(Event::FullscreenElement(true));
        h.step(Event::FullscreenEntered(true));
        assert_eq!(h.step(Event::Hidden), vec![]);
        // Shown by the second launch: observed as shown.
        let seen = h.observed(true, false);
        assert_eq!(seen, Some(Event::Observed(Visibility::Shown)));
        assert_eq!(h.step(seen.unwrap()), vec![]);
        assert_eq!(h.observed(true, false), None, "nothing to feed when in line");
        // Closed to the tray again, then the exit waits for Show.
        assert_eq!(h.step(Event::Hidden), vec![]);
        assert_eq!(h.observed(false, false), None);
        assert_eq!(h.step(Event::FullscreenElement(false)), vec![]);
        assert!(h.fullscreen());
        // Had the second hide not happened, the observed show applies the
        // exit at once, not after a later Show.
        let mut h = custom_host();
        h.step(Event::FullscreenElement(true));
        h.step(Event::FullscreenEntered(true));
        h.step(Event::Hidden);
        h.step(Event::FullscreenElement(false));
        assert_eq!(
            h.step(h.observed(true, false).unwrap()),
            vec![ExitFullscreen { minimized: false }, ShowCaptions]
        );
        // Shown minimised from the tray: minimised, and an exit keeps it so.
        let mut h = custom_host();
        h.step(Event::FullscreenElement(true));
        h.step(Event::FullscreenEntered(true));
        h.step(Event::Hidden);
        assert_eq!(h.observed(true, true), Some(Event::Observed(Visibility::Minimized)));
        h.step(Event::Observed(Visibility::Minimized));
        assert_eq!(h.step(Event::FullscreenElement(false)), vec![ExitFullscreen { minimized: true }, ShowCaptions]);
    }

    const PRIMARY: Display = Display { monitor: (0, 0, 1920, 1080), work: (0, 0, 1920, 1032), dpi: 96 };

    fn restored(normal: Bounds) -> SavedPlacement {
        SavedPlacement {
            show: SW_SHOWNORMAL,
            flags: 0,
            normal,
            rect: normal,
            arranged: false,
            workspace_offset: (0, 0),
            normal_offset: (0, 0),
            dpi: 96,
        }
    }

    #[test]
    fn exit_plan_keeps_snapped_and_maximised_windows() {
        let screen = &[PRIMARY];
        let base = restored((100, 100, 900, 700));
        // Plain restored window: the placement alone.
        assert_eq!(
            exit_plan(&base, false, screen, 96),
            ExitPlan { show: SW_SHOWNORMAL, flags: 0, normal: base.normal, then_rect: None }
        );
        // Taskbar on top (48 px): the same window in workspace coordinates,
        // and the placement comes back unchanged.
        let top_bar_display = Display { work: (0, 48, 1920, 1080), ..PRIMARY };
        let top_bar = SavedPlacement {
            normal: (100, 52, 900, 652),
            workspace_offset: (0, 48),
            normal_offset: (0, 48),
            ..base
        };
        assert_eq!(
            exit_plan(&top_bar, false, &[top_bar_display], 96),
            ExitPlan { show: SW_SHOWNORMAL, flags: 0, normal: top_bar.normal, then_rect: None }
        );
        // Taskbar on the left (64 px): likewise.
        let left_bar_display = Display { work: (64, 0, 1920, 1080), ..PRIMARY };
        let left_bar = SavedPlacement { normal_offset: (64, 0), workspace_offset: (64, 0), rect: (164, 100, 964, 700), ..base };
        assert_eq!(exit_plan(&left_bar, false, &[left_bar_display], 96).normal, base.normal);
        assert_eq!(exit_plan(&left_bar, false, &[left_bar_display], 96).then_rect, None);
        // Snapped to the left half: restore target kept, then the snapped rect.
        let snapped = SavedPlacement { rect: (0, 0, 960, 1032), arranged: true, ..base };
        assert_eq!(
            exit_plan(&snapped, false, screen, 96),
            ExitPlan { show: SW_SHOWNORMAL, flags: 0, normal: base.normal, then_rect: Some((0, 0, 960, 1032)) }
        );
        // Without IsWindowArranged, a rect that differs still counts.
        let snapped_old = SavedPlacement { arranged: false, ..snapped };
        assert_eq!(exit_plan(&snapped_old, false, screen, 96).then_rect, Some((0, 0, 960, 1032)));
        // Minimised now: the snapped rect, in workspace coordinates, becomes
        // the restore target.
        let snapped_top = SavedPlacement {
            workspace_offset: (0, 48),
            normal_offset: (0, 48),
            normal: (100, 52, 900, 652),
            rect: (0, 48, 960, 1080),
            ..snapped
        };
        assert_eq!(
            exit_plan(&snapped_top, true, &[top_bar_display], 96),
            ExitPlan { show: SW_SHOWMINNOACTIVE, flags: 0, normal: (0, 0, 960, 1032), then_rect: None }
        );
        assert_eq!(exit_plan(&base, true, screen, 96).normal, base.normal);
        // Maximised: the saved placement, never a rect.
        let maximized = SavedPlacement { show: SW_SHOWMAXIMIZED, rect: (-8, -8, 1928, 1048), ..base };
        assert_eq!(
            exit_plan(&maximized, false, screen, 96),
            ExitPlan { show: SW_SHOWMAXIMIZED, flags: 0, normal: base.normal, then_rect: None }
        );
        assert_eq!(
            exit_plan(&maximized, true, screen, 96),
            ExitPlan { show: SW_SHOWMINNOACTIVE, flags: WPF_RESTORETOMAXIMIZED, normal: base.normal, then_rect: None }
        );
        // No displays reported: the saved placement as it was.
        assert_eq!(exit_plan(&snapped, false, &[], 96).normal, base.normal);
    }

    #[test]
    fn exit_plan_skips_a_rect_on_a_disconnected_monitor() {
        // Snapped to the left half of a second monitor right of the first,
        // restore target on that monitor too.
        let second = Display { monitor: (1920, 0, 3840, 1080), work: (1920, 0, 3840, 1032), dpi: 96 };
        let snapped = SavedPlacement {
            normal: (2100, 100, 2900, 700),
            rect: (1920, 0, 2880, 1032),
            arranged: true,
            ..restored((0, 0, 0, 0))
        };
        assert_eq!(exit_plan(&snapped, false, &[PRIMARY, second], 96).then_rect, Some(snapped.rect));
        // That monitor is gone: no move to the old rect, and the restore
        // target is brought onto the primary (its size kept, at the right
        // edge, where it was nearest).
        assert_eq!(
            exit_plan(&snapped, false, &[PRIMARY], 96),
            ExitPlan { show: SW_SHOWNORMAL, flags: 0, normal: (1120, 100, 1920, 700), then_rect: None }
        );
        // Minimised now: the restore target, settled the same way.
        assert_eq!(exit_plan(&snapped, true, &[PRIMARY], 96).normal, (1120, 100, 1920, 700));
        assert_eq!(exit_plan(&snapped, true, &[PRIMARY, second], 96).normal, (1920, 0, 2880, 1032));
        // No monitors reported: never move.
        assert_eq!(exit_plan(&snapped, false, &[], 96).then_rect, None);
    }

    #[test]
    fn settle_brings_unreachable_targets_onto_a_monitor() {
        // A monitor above the primary; the window mostly on it, only its
        // bottom 50 px on the primary. Monitor gone: the title bar would be
        // out of reach, so the window moves down into the primary's work
        // area, same size.
        let above = (300, -950, 1100, 50);
        assert!(!on_screen(above, &[PRIMARY.work]));
        assert_eq!(settle(above, 96, &[PRIMARY]), Some(((300, 0, 1100, 1000), PRIMARY)));
        let saved = restored(above);
        assert_eq!(exit_plan(&saved, false, &[PRIMARY], 96).normal, (300, 0, 1100, 1000));
        assert_eq!(exit_plan(&saved, true, &[PRIMARY], 96).normal, (300, 0, 1100, 1000));
        let maximized = SavedPlacement { show: SW_SHOWMAXIMIZED, ..saved };
        assert_eq!(exit_plan(&maximized, false, &[PRIMARY], 96).normal, (300, 0, 1100, 1000));
        // Still reachable (a quarter and the title strip on the primary):
        // unchanged.
        let half = (300, 500, 1100, 1500);
        assert_eq!(settle(half, 96, &[PRIMARY]), Some((half, PRIMARY)));
        // A monitor to the left, at negative coordinates, gone: no overlap,
        // so the nearest work area (the primary), at its left edge.
        let left = (-1700, 200, -900, 800);
        assert_eq!(settle(left, 96, &[PRIMARY]), Some(((0, 200, 800, 800), PRIMARY)));
        // Only a monitor at negative coordinates left (primary gone), with
        // its taskbar on the left: into its work area, and the placement in
        // that monitor's workspace coordinates.
        let negative = Display { monitor: (-2560, -400, 0, 1040), work: (-2512, -400, 0, 1040), dpi: 96 };
        let on_primary = restored((100, 100, 900, 700));
        assert_eq!(settle(on_primary.normal, 96, &[negative]), Some(((-800, 100, 0, 700), negative)));
        assert_eq!(exit_plan(&on_primary, false, &[negative], 96).normal, (-800 - 48, 100, -48, 700));
        // Larger than the work area that is left: shrunk to it.
        let big = (1900, 0, 4400, 1400);
        assert_eq!(settle(big, 96, &[PRIMARY]), Some(((0, 0, 1920, 1032), PRIMARY)));
        // Nothing to settle on.
        assert_eq!(settle(big, 96, &[]), None);
    }

    #[test]
    fn restore_targets_allow_for_the_dpi_change() {
        // Saved at 100 % on a monitor now gone; the remaining one is 150 %.
        let hidpi = Display { monitor: (0, 0, 3840, 2160), work: (0, 0, 3840, 2112), dpi: 144 };
        let gone = restored((-1700, 100, -900, 700));
        // Settled: 800 x 600 at 100 % is 1200 x 900 at 150 %.
        assert_eq!(settle(gone.normal, 96, &[hidpi]), Some(((0, 100, 1200, 1000), hidpi)));
        // The window is at 150 % now (it was refit there): no DPI change on
        // restore, the settled size is set as it is.
        assert_eq!(exit_plan(&gone, false, &[hidpi], 144).normal, (0, 100, 1200, 1000));
        // At 100 % now (fullscreen on a 100 % monitor): the move scales it
        // by 1.5, so it is given 800 x 600.
        let lodpi = Display { monitor: (3840, 0, 5760, 1080), work: (3840, 0, 5760, 1032), dpi: 96 };
        assert_eq!(exit_plan(&gone, false, &[hidpi, lodpi], 96).normal, (0, 100, 800, 700));
        // Shrinking for a small work area happens at the target DPI.
        let small = Display { monitor: (0, 0, 1280, 720), work: (0, 0, 1280, 680), dpi: 144 };
        assert_eq!(settle(gone.normal, 96, &[small]), Some(((0, 0, 1200, 680), small)));
        // Unchanged monitors and DPI: nothing scaled.
        let here = restored((100, 100, 900, 700));
        assert_eq!(exit_plan(&here, false, &[PRIMARY], 96).normal, here.normal);
        // Snapped on a 150 % monitor, fullscreen moved to a 100 % one: the
        // placement moves it back to 150 % (so its restore target is given
        // at 100 % sizes), then the snapped rect is a move within 150 %.
        let snapped = SavedPlacement {
            rect: (0, 0, 1920, 2112),
            arranged: true,
            dpi: 144,
            ..restored((200, 200, 1400, 1100))
        };
        assert_eq!(
            exit_plan(&snapped, false, &[hidpi, lodpi], 96),
            ExitPlan { show: SW_SHOWNORMAL, flags: 0, normal: (200, 200, 1000, 800), then_rect: Some((0, 0, 1920, 2112)) }
        );
        // Snapped on the 100 % monitor, restore target on the 150 % one:
        // after the placement it is at 150 %, so the snapped rect is given
        // at 150 % sizes.
        let split = SavedPlacement {
            rect: (3840, 0, 4800, 1032),
            arranged: true,
            dpi: 96,
            ..restored((200, 200, 1400, 1100))
        };
        assert_eq!(exit_plan(&split, false, &[hidpi, lodpi], 96).then_rect, Some((3840, 0, 5280, 1548)));
    }

    #[test]
    fn settle_survives_an_empty_work_area() {
        // An empty work area is ignored (no panic, nothing to settle on);
        // the placement is left to Windows.
        let empty = Display { monitor: (0, 0, 0, 0), work: (0, 0, 0, 0), dpi: 96 };
        assert_eq!(settle((-2000, -2000, -1000, -1000), 96, &[empty]), None);
        assert_eq!(
            settle((-2000, -2000, -1000, -1000), 96, &[empty, PRIMARY]),
            Some(((0, 0, 1000, 1000), PRIMARY))
        );
        let saved = restored((-2000, -2000, -1000, -1000));
        assert_eq!(exit_plan(&saved, false, &[empty], 96).normal, saved.normal);
    }

    #[test]
    fn on_screen_needs_a_quarter_and_the_top_strip() {
        let screen: &[Bounds] = &[(0, 0, 1920, 1080)];
        assert!(on_screen((100, 100, 900, 700), screen));
        // Hanging off the right edge with a fifth visible: too little.
        assert!(!on_screen((1750, 100, 2550, 700), screen));
        // Half visible: fine.
        assert!(on_screen((1520, 100, 2320, 700), screen));
        // Title strip above the top of every monitor: not reachable.
        assert!(!on_screen((100, -40, 900, 1000), screen));
        // Split across two monitors: the parts add up.
        let two: &[Bounds] = &[(0, 0, 1920, 1080), (1920, 0, 3840, 1080)];
        assert!(on_screen((1500, 100, 2300, 700), two));
        // Empty rectangle.
        assert!(!on_screen((10, 10, 10, 10), screen));
    }

    #[test]
    fn fullscreen_styles_round_trip() {
        let visible = 0x1000_0000;
        let maximized = 0x0100_0000;
        let style = WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | visible;
        let exstyle = 0x0000_0100 | 0x0000_0010; // window edge + accept files
        let (fs, fx) = fullscreen_styles(style, exstyle);
        assert_eq!(fs & (WS_CAPTION | WS_THICKFRAME | WS_MAXIMIZEBOX), 0);
        assert_ne!(fs & WS_SYSMENU, 0, "Alt+Space keeps its menu");
        assert_ne!(fs & WS_MINIMIZEBOX, 0, "the taskbar can still minimise it");
        assert_eq!(fx, 0x0000_0010);
        // Restored: saved frame bits, current state bits.
        assert_eq!(restored_styles((fs | maximized, fx), (style, exstyle)), (style | maximized, exstyle));
        assert_eq!(restored_styles((fs & !visible, fx), (style, exstyle)).0 & visible, 0);
    }

    #[test]
    fn exit_restores_maximised_or_restored_and_keeps_minimised() {
        assert_eq!(exit_show(SW_SHOWMAXIMIZED, 0, false), (SW_SHOWMAXIMIZED, 0));
        assert_eq!(exit_show(SW_SHOWNORMAL, WPF_RESTORETOMAXIMIZED, false), (SW_SHOWNORMAL, 0));
        assert_eq!(exit_show(SW_SHOWMAXIMIZED, 0, true), (SW_SHOWMINNOACTIVE, WPF_RESTORETOMAXIMIZED));
        assert_eq!(exit_show(SW_SHOWNORMAL, WPF_RESTORETOMAXIMIZED, true), (SW_SHOWMINNOACTIVE, 0));
        // An odd saved command (minimised) comes back restored.
        assert_eq!(exit_show(2, 0, false), (SW_SHOWNORMAL, 0));
    }

    #[test]
    fn cover_puts_the_client_area_on_the_monitor() {
        let monitor = (1920, 0, 3840, 1080);
        // Native titlebar style removed: client == window.
        assert_eq!(cover(monitor, (1920, 0, 3840, 1080), (1920, 0, 3840, 1080)), monitor);
        // tao's undecorated shadow insets (left/right/bottom 8 px).
        assert_eq!(cover(monitor, (100, 100, 900, 700), (108, 100, 892, 692)), (1912, 0, 3848, 1088));
        // A client larger than the window (never) does not shrink it.
        assert_eq!(cover(monitor, (0, 0, 10, 10), (-1, -1, 11, 11)), monitor);
        // The region keeps the client area only.
        let window = (1912, 0, 3848, 1088);
        assert_eq!(client_region(window, monitor), (8, 0, 1928, 1080));
    }
}
