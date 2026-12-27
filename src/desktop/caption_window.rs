//! Native Minimise / Maximise / Close for the frameless Windows app.
//!
//! With custom chrome on, the page draws its header and reserves space at its
//! top right; this module puts the three caption buttons there: real Win32
//! `BUTTON` controls (`BS_OWNERDRAW`, window text "Minimise", "Maximise" or
//! "Restore", "Close"), so Narrator and other MSAA / UIA clients get button
//! roles, names and Invoke, inside a small container child window
//! (`WS_CHILD | WS_CLIPSIBLINGS`, kept above the WebView2 host window). A
//! subclass paints them and handles the mouse itself (press and release on the
//! same button; the buttons never take keyboard focus), so no page message can
//! minimise, maximise or close the window. A second, invisible child window
//! along the top edge starts the native top resize. The page only supplies the
//! header height and theme colours (`caption::Colors`), both validated. When
//! they exist and show is decided by `host_state` (hidden during fullscreen,
//! for example); this module only does what it is told.
//!
//! Activation, exactly one path each: the mouse (press and release on the
//! same button, handled in the subclass, which never passes mouse input to
//! the button class, so no `BN_CLICKED` follows and page focus stays);
//! `BM_CLICK` from MSAA DoDefaultAction or UIA Invoke (handled in the
//! subclass, not passed on, so again no `BN_CLICKED`); and the keyboard on a
//! button that an assistive tool focused (the button class turns Space into
//! `BN_CLICKED`, handled by the container). A focused button draws a 2 px
//! focus ring in the page's `--focus` colour.
//!
//! Everything runs on the event-loop thread that owns the top-level window.

use std::cell::RefCell;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, COLOR_WINDOW, CreateFontW, CreateSolidBrush,
    DEFAULT_CHARSET, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW,
    EndPaint, FF_DONTCARE, FW_NORMAL, FillRect, HBRUSH, HGDIOBJ, InvalidateRect, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_CLICK, BN_CLICKED, BS_OWNERDRAW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    EnableMenuItem, GW_CHILD, GW_HWNDNEXT, GWL_STYLE, GetClientRect, GetCursorPos, GetForegroundWindow,
    GetSystemMenu, GetWindow, GetWindowLongPtrW, HMENU, HTTOP, HWND_TOP, IDC_ARROW, IDC_SIZENS, IsIconic,
    IsWindow, IsZoomed, LWA_ALPHA, LoadCursorW, MF_BYCOMMAND, MF_ENABLED, MF_GRAYED, PostMessageW,
    RegisterClassExW, SC_CLOSE, SC_MAXIMIZE, SC_MINIMIZE, SC_MOVE, SC_RESTORE, SC_SIZE, SW_HIDE,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SetCursor, SetLayeredWindowAttributes, SetWindowLongPtrW,
    SetWindowPos, SetWindowTextW, ShowWindow, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CAPTURECHANGED, WM_COMMAND, WM_ERASEBKGND, WM_KILLFOCUS,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCDESTROY, WM_NCLBUTTONDOWN,
    WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS, WM_SYSCOMMAND, WNDCLASSEXW, WS_CHILD,
    WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use super::caption::{self, Button, Colors, Layout};

const WM_MOUSELEAVE: u32 = 0x02A3;
const CONTAINER_CLASS: PCWSTR = w!("NoiseCaptionButtons");
const STRIP_CLASS: PCWSTR = w!("NoiseCaptionResizeTop");
/// Segoe MDL2 Assets (Windows 10 and 11): the system caption glyphs.
const GLYPH_FONT: PCWSTR = w!("Segoe MDL2 Assets");
const GLYPH_SIZE: f64 = 10.0;

struct State {
    parent: HWND,
    container: HWND,
    /// In `Button::ALL` order.
    buttons: [HWND; 3],
    strip: HWND,
    shown: bool,
    /// The Maximise button's current name (Restore while maximised).
    named_restore: bool,
    header: f64,
    zoom: f64,
    zoom_aware: bool,
    colors: Colors,
    layout: Layout,
    hover: Option<Button>,
    tracking: Option<Button>,
    pressed: Option<Button>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn index(button: Button) -> usize {
    match button {
        Button::Minimize => 0,
        Button::Maximize => 1,
        Button::Close => 2,
    }
}

fn button_name(button: Button, maximized: bool) -> PCWSTR {
    match button {
        Button::Minimize => w!("Minimize"),
        Button::Maximize if maximized => w!("Restore"),
        Button::Maximize => w!("Maximize"),
        Button::Close => w!("Close"),
    }
}

/// Destroy any live caption child windows on exit so nothing outlives the
/// event loop.
pub fn shutdown() {
    let state = STATE.with(|s| s.borrow_mut().take());
    if let Some(st) = state {
        // SAFETY: destroying our own child windows on their owning thread.
        unsafe {
            for hwnd in [st.strip, st.container] {
                if IsWindow(Some(hwnd)).as_bool() {
                    let _ = DestroyWindow(hwnd);
                }
            }
        }
    }
}

/// Create the caption windows on `parent`, hidden. Any failure destroys
/// what was made and leaves no state behind.
pub fn create(parent: isize) -> windows::core::Result<()> {
    let parent = HWND(parent as *mut core::ffi::c_void);
    if STATE.with(|s| s.borrow().as_ref().is_some_and(|st| st.parent == parent)) {
        return Ok(());
    }
    let (container, buttons, strip) = create_windows(parent)?;
    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            parent,
            container,
            buttons,
            strip,
            shown: false,
            named_restore: false,
            header: caption::DEFAULT_HEADER,
            zoom: 1.0,
            zoom_aware: false,
            colors: Colors::default(),
            layout: caption::layout(0, 1.0, caption::DEFAULT_HEADER, false),
            hover: None,
            tracking: None,
            pressed: None,
        })
    });
    Ok(())
}

/// The page's header height (CSS px) and colours; applied at once if shown.
pub fn set_style(header: f64, colors: Colors) {
    let shown = STATE.with(|s| {
        s.borrow_mut().as_mut().map(|st| {
            st.header = caption::clamp_header(header);
            st.colors = colors;
            st.shown
        })
    });
    if shown == Some(true) {
        relayout();
        invalidate();
    }
}

/// Update the active page zoom factor (W198) and whether the current page
/// adjusts `--caption-reserve` dynamically; relayout immediately when shown.
pub fn set_zoom(zoom: f64, zoom_aware: bool) {
    let zoom = if zoom.is_finite() && zoom > 0.0 { zoom.clamp(0.8, 2.0) } else { 1.0 };
    let changed = STATE.with(|s| {
        s.borrow_mut().as_mut().map(|st| {
            let diff = (st.zoom - zoom).abs() > 1e-4 || st.zoom_aware != zoom_aware;
            st.zoom = zoom;
            st.zoom_aware = zoom_aware;
            diff && st.shown
        })
    });
    if changed == Some(true) {
        relayout();
        invalidate();
    }
}

/// Show (placed for the current size) or hide the caption windows.
pub fn set_visible(visible: bool) {
    let windows = STATE.with(|s| {
        s.borrow_mut().as_mut().map(|st| {
            st.shown = visible;
            reset_input(st);
            (st.container, st.strip)
        })
    });
    match windows {
        Some(_) if visible => relayout(),
        Some((container, strip)) => hide_windows(container, strip),
        None => {}
    }
}

fn reset_input(st: &mut State) {
    st.hover = None;
    st.tracking = None;
    st.pressed = None;
}

fn hide_windows(container: HWND, strip: HWND) {
    // SAFETY: plain calls on our own child windows.
    unsafe {
        let _ = ShowWindow(container, SW_HIDE);
        let _ = ShowWindow(strip, SW_HIDE);
    }
}

fn clip_siblings(hwnd: HWND) {
    // SAFETY: style query and update on a child window of ours; a stale
    // handle makes both fail harmlessly.
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return;
        }
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        if style & WS_CLIPSIBLINGS.0 as isize == 0 {
            SetWindowLongPtrW(hwnd, GWL_STYLE, style | WS_CLIPSIBLINGS.0 as isize);
        }
    }
}

/// Every other child of `parent` (the WebView2 host window of each open
/// server, shown or hidden) gets `WS_CLIPSIBLINGS`, so none paints over the
/// caption windows.
fn clip_hosts(parent: HWND, container: HWND, strip: HWND) {
    // SAFETY: window queries; stale handles fail harmlessly.
    unsafe {
        let mut child = GetWindow(parent, GW_CHILD).ok();
        while let Some(hwnd) = child {
            if hwnd != container && hwnd != strip {
                clip_siblings(hwnd);
            }
            child = GetWindow(hwnd, GW_HWNDNEXT).ok();
        }
    }
}

/// Place the caption windows for the parent's current size, DPI and
/// maximised state, above the WebView hosts. Call after any resize or DPI
/// change.
pub fn relayout() {
    // Compute under the borrow, call Win32 after it: SetWindowPos and
    // SetWindowText send messages to our window procedures synchronously.
    let plan = STATE.with(|s| {
        let mut state = s.borrow_mut();
        let st = state.as_mut()?;
        if !st.shown {
            return None;
        }
        let mut client = RECT::default();
        // SAFETY: queries on the parent window handle we were given.
        let (scale, maximized) = unsafe {
            // Minimised: the client area is empty; placed again on restore.
            if IsIconic(st.parent).as_bool() {
                return None;
            }
            GetClientRect(st.parent, &mut client).ok()?;
            let dpi = GetDpiForWindow(st.parent);
            (if dpi == 0 { 1.0 } else { f64::from(dpi) / 96.0 }, IsZoomed(st.parent).as_bool())
        };
        st.layout = caption::layout_zoomed(
            client.right - client.left,
            scale,
            st.zoom,
            st.zoom_aware,
            st.header,
            maximized,
        );
        let rename = (st.named_restore != maximized).then_some(maximized);
        st.named_restore = maximized;
        Some((st.parent, st.container, st.buttons, st.strip, st.layout, rename))
    });
    let Some((parent, container, buttons, strip, layout, rename)) = plan else { return };
    clip_hosts(parent, container, strip);
    let flags = SWP_NOACTIVATE | SWP_SHOWWINDOW;
    // SAFETY: our own child windows; HWND_TOP keeps them above the WebView.
    unsafe {
        if let Some(maximized) = rename {
            let _ = SetWindowTextW(buttons[1], button_name(Button::Maximize, maximized));
        }
        let b = layout.buttons;
        let _ = SetWindowPos(container, Some(HWND_TOP), b.x, b.y, b.w, b.h, flags);
        for button in Button::ALL {
            let r = caption::button_rect(&layout, button);
            let _ = SetWindowPos(buttons[index(button)], None, r.x, r.y, r.w, r.h, SWP_NOACTIVATE);
            let _ = InvalidateRect(Some(buttons[index(button)]), None, false);
        }
        match layout.strip {
            Some(r) => {
                let _ = SetWindowPos(strip, Some(HWND_TOP), r.x, r.y, r.w, r.h, flags);
            }
            None => {
                let _ = ShowWindow(strip, SW_HIDE);
            }
        }
    }
}

/// Repaint (the window became active or inactive).
pub fn invalidate() {
    let buttons = STATE.with(|s| s.borrow().as_ref().filter(|st| st.shown).map(|st| st.buttons));
    if let Some(buttons) = buttons {
        repaint(&buttons);
    }
}

fn repaint(buttons: &[HWND; 3]) {
    // SAFETY: our own child windows.
    unsafe {
        for hwnd in buttons {
            let _ = InvalidateRect(Some(*hwnd), None, false);
        }
    }
}

type WndProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

fn create_windows(parent: HWND) -> windows::core::Result<(HWND, [HWND; 3], HWND)> {
    let mut made: Vec<HWND> = Vec::new();
    let result = create_into(parent, &mut made);
    if result.is_err() {
        // Nothing half-built stays behind: destroying the container takes
        // its buttons with it; the rest go one by one.
        for hwnd in made.into_iter().rev() {
            // SAFETY: windows this function created on this thread.
            unsafe {
                if IsWindow(Some(hwnd)).as_bool() {
                    let _ = DestroyWindow(hwnd);
                }
            }
        }
    }
    result
}

fn create_into(parent: HWND, made: &mut Vec<HWND>) -> windows::core::Result<(HWND, [HWND; 3], HWND)> {
    // SAFETY: standard class registration and child window creation on the
    // thread that owns `parent`. Registering twice fails harmlessly.
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        for (class, proc, cursor) in [
            (CONTAINER_CLASS, container_proc as WndProc, IDC_ARROW),
            (STRIP_CLASS, strip_proc as WndProc, IDC_SIZENS),
        ] {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(proc),
                hInstance: instance,
                hCursor: LoadCursorW(None, cursor)?,
                hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as usize as *mut core::ffi::c_void),
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
        // Siblings (the WebView2 host) must not paint over the caption.
        let mut child = GetWindow(parent, GW_CHILD).ok();
        while let Some(hwnd) = child {
            clip_siblings(hwnd);
            child = GetWindow(hwnd, GW_HWNDNEXT).ok();
        }
        let container = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CONTAINER_CLASS,
            w!("Window"),
            WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
            0,
            0,
            0,
            0,
            Some(parent),
            None,
            Some(instance),
            None,
        )?;
        made.push(container);
        let mut buttons = [HWND::default(); 3];
        for button in Button::ALL {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                button_name(button, false),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_OWNERDRAW as u32),
                0,
                0,
                0,
                0,
                Some(container),
                Some(HMENU((index(button) + 1) as *mut core::ffi::c_void)),
                Some(instance),
                None,
            )?;
            buttons[index(button)] = hwnd;
            if !SetWindowSubclass(hwnd, Some(button_proc), index(button), 0).as_bool() {
                return Err(windows::core::Error::from_thread());
            }
        }
        // The strip spans the rail, sidebar and header tops, so it must not
        // paint: a layered child (Windows 8+, declared in Noise.manifest) at
        // alpha 1/255 is invisible yet still takes the mouse.
        let strip = CreateWindowExW(
            WS_EX_LAYERED,
            STRIP_CLASS,
            PCWSTR::null(),
            WS_CHILD | WS_CLIPSIBLINGS,
            0,
            0,
            0,
            0,
            Some(parent),
            None,
            Some(instance),
            None,
        )?;
        made.push(strip);
        SetLayeredWindowAttributes(strip, COLORREF(0), 1, LWA_ALPHA)?;
        Ok((container, buttons, strip))
    }
}

fn point(lparam: LPARAM) -> (i32, i32) {
    let v = lparam.0 as u32;
    (i32::from((v & 0xffff) as u16 as i16), i32::from((v >> 16) as u16 as i16))
}

unsafe extern "system" fn container_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        // The buttons cover it entirely.
        WM_ERASEBKGND => LRESULT(1),
        // Keyboard activation of a focused button (see the module notes).
        WM_COMMAND if (wparam.0 >> 16) & 0xffff == BN_CLICKED as usize => {
            let from = HWND(lparam.0 as *mut core::ffi::c_void);
            let target = STATE.with(|s| {
                let state = s.try_borrow().ok()?;
                let st = state.as_ref()?;
                let i = st.buttons.iter().position(|&b| b == from && !b.is_invalid())?;
                Some((st.parent, Button::ALL[i]))
            });
            if let Some((parent, button)) = target {
                act(parent, button);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            STATE.with(|s| {
                if let Ok(mut state) = s.try_borrow_mut()
                    && state.as_ref().is_some_and(|st| st.container == hwnd)
                {
                    state.take();
                }
            });
            // SAFETY: default handling while our container is torn down.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Change the state and repaint the buttons if their hover or press state
/// changed; skipped while the state is busy (a message sent during
/// `relayout`).
fn update(change: impl FnOnce(&mut State)) {
    let changed = STATE.with(|s| {
        let mut state = s.try_borrow_mut().ok()?;
        let st = state.as_mut()?;
        let before = (st.hover, st.pressed);
        change(st);
        ((st.hover, st.pressed) != before).then_some(st.buttons)
    });
    if let Some(buttons) = &changed {
        repaint(buttons);
    }
}

/// The three `BUTTON` controls: painting, hover, press and release, and
/// `BM_CLICK` (what MSAA DoDefaultAction and UIA Invoke send). Mouse input is
/// handled here, not by the button class, so they never take focus.
unsafe extern "system" fn button_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    let button = Button::ALL[id.min(2)];
    let inside = |lparam: LPARAM| {
        let (x, y) = point(lparam);
        let mut r = RECT::default();
        // SAFETY: our own window.
        unsafe { GetClientRect(hwnd, &mut r).is_ok() && x >= 0 && y >= 0 && x < r.right && y < r.bottom }
    };
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            paint(hwnd, button);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let over = inside(lparam).then_some(button);
            let mut track = false;
            update(|st| {
                st.hover = over;
                if over.is_some() && st.tracking != over {
                    st.tracking = over;
                    track = true;
                }
            });
            if track {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: our own window.
                unsafe {
                    let _ = TrackMouseEvent(&mut tme);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            update(|st| {
                if st.tracking == Some(button) {
                    st.tracking = None;
                }
                if st.hover == Some(button) {
                    st.hover = None;
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            update(|st| {
                st.pressed = Some(button);
                st.hover = Some(button);
            });
            // SAFETY: capture our own window while the button is held.
            unsafe {
                SetCapture(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let released = inside(lparam);
            let mut parent = None;
            update(|st| {
                if st.pressed.take() == Some(button) && released {
                    parent = Some(st.parent);
                }
            });
            // SAFETY: releasing our own capture; WM_CAPTURECHANGED follows.
            unsafe {
                let _ = ReleaseCapture();
            }
            if let Some(parent) = parent {
                act(parent, button);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            update(|st| st.pressed = None);
            LRESULT(0)
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            // SAFETY: default handling, then repaint for the focus ring.
            unsafe {
                let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                let _ = InvalidateRect(Some(hwnd), None, false);
                result
            }
        }
        WM_RBUTTONUP => {
            if inside(lparam)
                && let Some(parent) = STATE.with(|s| s.try_borrow().ok().and_then(|st| st.as_ref().map(|st| st.parent)))
            {
                show_system_menu(parent);
            }
            LRESULT(0)
        }
        BM_CLICK => {
            let parent = STATE.with(|s| s.try_borrow().ok().and_then(|st| st.as_ref().map(|st| st.parent)));
            if let Some(parent) = parent {
                act(parent, button);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            // SAFETY: Microsoft requires removing every SetWindowSubclass
            // handler during WM_NCDESTROY on its owning thread.
            unsafe {
                let _ = RemoveWindowSubclass(hwnd, Some(button_proc), id);
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
        }
        // SAFETY: the button class handles the rest (text, accessibility).
        _ => unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) },
    }
}

/// Show the native window system menu (Restore, Move, Size, Minimize,
/// Maximize, Close) at the pointer when right-clicking the custom caption
/// buttons or top resize strip.
fn show_system_menu(parent: HWND) {
    // SAFETY: queries and popup menu on our own top-level window on its UI thread.
    unsafe {
        let menu = GetSystemMenu(parent, false);
        if menu.is_invalid() {
            return;
        }
        let mut pos = POINT::default();
        if GetCursorPos(&mut pos).is_err() {
            return;
        }
        let maximized = IsZoomed(parent).as_bool();
        let _ = EnableMenuItem(
            menu,
            SC_RESTORE,
            MF_BYCOMMAND | if maximized { MF_ENABLED } else { MF_GRAYED },
        );
        let _ = EnableMenuItem(
            menu,
            SC_MOVE,
            MF_BYCOMMAND | if maximized { MF_GRAYED } else { MF_ENABLED },
        );
        let _ = EnableMenuItem(
            menu,
            SC_SIZE,
            MF_BYCOMMAND | if maximized { MF_GRAYED } else { MF_ENABLED },
        );
        let _ = EnableMenuItem(menu, SC_MINIMIZE, MF_BYCOMMAND | MF_ENABLED);
        let _ = EnableMenuItem(
            menu,
            SC_MAXIMIZE,
            MF_BYCOMMAND | if maximized { MF_GRAYED } else { MF_ENABLED },
        );
        let _ = EnableMenuItem(menu, SC_CLOSE, MF_BYCOMMAND | MF_ENABLED);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pos.x,
            pos.y,
            None,
            parent,
            None,
        );
        if cmd.0 != 0 {
            let _ = PostMessageW(Some(parent), WM_SYSCOMMAND, WPARAM(cmd.0 as usize), LPARAM(0));
        }
    }
}

/// The same system commands the native caption buttons send, so the window
/// and tao's state follow the usual path (Close goes through the app's
/// close handling, minimise-to-tray included).
fn act(parent: HWND, button: Button) {
    // SAFETY: a query and a posted message to our own top-level window.
    unsafe {
        let command = match button {
            Button::Minimize => SC_MINIMIZE,
            Button::Maximize if IsZoomed(parent).as_bool() => SC_RESTORE,
            Button::Maximize => SC_MAXIMIZE,
            Button::Close => SC_CLOSE,
        };
        let _ = PostMessageW(Some(parent), WM_SYSCOMMAND, WPARAM(command as usize), LPARAM(0));
    }
}

fn paint(hwnd: HWND, button: Button) {
    let snapshot = STATE.with(|s| {
        let state = s.try_borrow().ok()?;
        let st = state.as_ref()?;
        Some((st.parent, st.colors, st.hover, st.pressed, st.zoom, st.zoom_aware))
    });
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: a standard WM_PAINT cycle on our own window; every GDI object
    // created here is selected out and deleted before returning.
    unsafe {
        let hdc = BeginPaint(hwnd, &mut ps);
        if let Some((parent, colors, hover, pressed, zoom, zoom_aware)) = snapshot {
            let mut rect = RECT::default();
            let _ = GetClientRect(hwnd, &mut rect);
            let active = GetForegroundWindow() == parent;
            let maximized = IsZoomed(parent).as_bool();
            let dpi = GetDpiForWindow(parent);
            let scale = if dpi == 0 { 1.0 } else { f64::from(dpi) / 96.0 };
            let glyph_scale = if zoom_aware { scale } else { scale * zoom };
            let look = caption::look(
                &colors,
                button,
                hover == Some(button),
                pressed == Some(button) && hover == Some(button),
                active,
            );
            let brush = CreateSolidBrush(COLORREF(look.bg));
            FillRect(hdc, &rect, brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            let font = CreateFontW(
                -((GLYPH_SIZE * glyph_scale).round() as i32),
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                FF_DONTCARE.0 as u32,
                GLYPH_FONT,
            );
            let old_font = SelectObject(hdc, HGDIOBJ(font.0));
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, COLORREF(look.fg));
            let glyph = match button {
                Button::Minimize => '\u{E921}',
                Button::Maximize if maximized => '\u{E923}',
                Button::Maximize => '\u{E922}',
                Button::Close => '\u{E8BB}',
            };
            let mut text = [glyph as u16];
            let box_rect = rect;
            DrawTextW(hdc, &mut text, &mut rect, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            if GetFocus() == hwnd {
                let ring = CreateSolidBrush(COLORREF(caption::readable_ink(look.bg, colors.focus, look.fg)));
                let area = caption::Rect {
                    x: box_rect.left,
                    y: box_rect.top,
                    w: box_rect.right - box_rect.left,
                    h: box_rect.bottom - box_rect.top,
                };
                let width = (caption::FOCUS_RING * scale).round() as i32;
                for band in caption::focus_ring(area, width) {
                    let r = RECT { left: band.x, top: band.y, right: band.x + band.w, bottom: band.y + band.h };
                    FillRect(hdc, &r, ring);
                }
                let _ = DeleteObject(HGDIOBJ(ring.0));
            }
            SelectObject(hdc, old_font);
            let _ = DeleteObject(HGDIOBJ(font.0));
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

unsafe extern "system" fn strip_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_SETCURSOR => {
            // SAFETY: a shared system cursor.
            unsafe {
                if let Ok(cursor) = LoadCursorW(None, IDC_SIZENS) {
                    SetCursor(Some(cursor));
                }
            }
            LRESULT(1)
        }
        WM_LBUTTONDOWN => {
            let parent = STATE.with(|s| s.try_borrow().ok().and_then(|st| st.as_ref().map(|st| st.parent)));
            if let Some(parent) = parent {
                // The system's own top-edge resize, as a press on the
                // parent's top border would start it.
                // SAFETY: cursor query and a posted message to our window.
                unsafe {
                    let mut pos = POINT::default();
                    let _ = GetCursorPos(&mut pos);
                    let _ = ReleaseCapture();
                    let packed = ((pos.y as u16 as u32) << 16) | (pos.x as u16 as u32);
                    let _ = PostMessageW(
                        Some(parent),
                        WM_NCLBUTTONDOWN,
                        WPARAM(HTTOP as usize),
                        LPARAM(packed as isize),
                    );
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            if let Some(parent) = STATE.with(|s| s.try_borrow().ok().and_then(|st| st.as_ref().map(|st| st.parent))) {
                show_system_menu(parent);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            // Nothing to draw (see `create_into`); validate the region.
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: an empty paint cycle on our own window.
            unsafe {
                BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
