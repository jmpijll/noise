//! Noise-branded notifications (rc.3 F-10). WebView2's own notification
//! popup names the page's origin ("127.0.0.1:5391") with a blank icon; the
//! app shows the page's notification as a balloon on its tray icon instead,
//! which Windows presents as a toast from Noise (the executable's name and
//! icon). Clicking it shows Noise on the conversation it named.
//!
//! The tray icon is tray-icon's first and only icon on its own window:
//! `(hWnd, uID 1)` identifies it, and its callback message carries the
//! balloon click. Event-loop thread only.

use std::sync::Mutex;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{
    DefSubclassProc, NIF_INFO, NIIF_INFO, NIIF_RESPECT_QUIET_TIME, NIM_MODIFY, NOTIFYICONDATAW,
    SetWindowSubclass, Shell_NotifyIconW,
};

/// tray-icon's identity for its first icon, and its callback message.
const TRAY_UID: u32 = 1;
const WM_USER_TRAYICON: u32 = 6002;
/// `NIN_BALLOONUSERCLICK` (WM_USER + 5).
const NIN_BALLOONUSERCLICK: u32 = 0x0405;
const SUBCLASS_ID: usize = 0x4e6f_6973;

pub fn create_icon(icon: tray_icon::Icon, menu: tray_icon::menu::Menu) -> tray_icon::Result<tray_icon::TrayIcon> {
    // In tray-icon 0.27 the builder allocates a generated string ID from
    // the same counter as the Win32 uID. Supply our own string ID so the
    // first and only native icon really gets TRAY_UID.
    tray_icon::TrayIcon::with_id("noise", tray_icon::TrayIconAttributes {
        menu: Some(Box::new(menu)),
        tooltip: Some("Noise".into()),
        icon: Some(icon),
        ..Default::default()
    })
}

static ON_CLICK: Mutex<Option<Box<dyn Fn() + Send>>> = Mutex::new(None);

/// Watch the tray icon's window for balloon clicks.
pub fn install(tray_hwnd: isize, on_click: impl Fn() + Send + 'static) {
    *ON_CLICK.lock().unwrap() = Some(Box::new(on_click));
    unsafe extern "system" fn proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        if msg == WM_USER_TRAYICON
            && (lparam.0 as u32 & 0xffff) == NIN_BALLOONUSERCLICK
            && let Some(click) = ON_CLICK.lock().unwrap().as_ref()
        {
            click();
        }
        // SAFETY: the default handling for a subclassed window.
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }
    // SAFETY: the tray window lives as long as the tray icon, which lives as
    // long as the event loop; the subclass procedure is a plain function.
    unsafe {
        let _ = SetWindowSubclass(HWND(tray_hwnd as *mut _), Some(proc), SUBCLASS_ID, 0);
    }
}

/// Copy `text` into a fixed UTF-16 field, cut to fit with its terminator.
fn fill(field: &mut [u16], text: &str) {
    let clean: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let mut n = 0;
    for unit in clean.encode_utf16() {
        if n + 1 >= field.len() {
            break;
        }
        field[n] = unit;
        n += 1;
    }
    // Do not end on half a surrogate pair.
    if n > 0 && (0xd800..0xdc00).contains(&field[n - 1]) {
        n -= 1;
    }
    field[n] = 0;
}

/// Show `title` / `body` from the tray icon. Windows keeps quiet hours and
/// Focus (`NIIF_RESPECT_QUIET_TIME`).
pub fn show(tray_hwnd: isize, title: &str, body: &str) -> bool {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: HWND(tray_hwnd as *mut _),
        uID: TRAY_UID,
        uFlags: NIF_INFO,
        dwInfoFlags: NIIF_INFO | NIIF_RESPECT_QUIET_TIME,
        ..Default::default()
    };
    fill(&mut data.szInfoTitle, title);
    fill(&mut data.szInfo, body);
    // SAFETY: a size-initialised NOTIFYICONDATAW for our own icon.
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &data).as_bool() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an interactive Windows shell and a fresh process for the first tray icon"]
    fn windows_shell_finds_the_notification_target() {
        let rgba = super::super::icon::render_noise_icon_rgba(32);
        let icon = tray_icon::Icon::from_rgba(rgba, 32, 32).unwrap();
        let tray = create_icon(icon, tray_icon::menu::Menu::new()).unwrap();
        // Empty info verifies the target without posting a visible balloon.
        assert!(show(tray.window_handle() as isize, "", ""));
    }

    #[test]
    fn notification_text_is_cut_to_fit() {
        let mut field = [1u16; 8];
        fill(&mut field, "Noise\n#general and more");
        assert_eq!(String::from_utf16_lossy(&field[..7]), "Noise #");
        assert_eq!(field[7], 0);
        let mut field = [1u16; 4];
        fill(&mut field, "ab😀");
        assert_eq!(&field[..3], &[b'a' as u16, b'b' as u16, 0], "no half surrogate");
    }
}
