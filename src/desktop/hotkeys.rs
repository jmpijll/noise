//! Sub-millisecond global Push-to-Talk (keyboard + Mouse 4/5/Middle) and global
//! Mute/Deafen hotkeys via Win32 `WH_KEYBOARD_LL` + `WH_MOUSE_LL` hooks.
//! Works reliably inside fullscreen games with zero polling lag.

use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, AtomicU32, Ordering},
};

#[derive(Clone, Debug)]
pub enum HotkeyEvent {
    PttChanged(bool),
    ToggleMute,
    ToggleDeafen,
    CapturedPttKey { vk: u32, label: String },
}

type Callback = Box<dyn Fn(HotkeyEvent) + Send + Sync + 'static>;

static CALLBACK: OnceLock<Callback> = OnceLock::new();
static PTT_ENABLED: AtomicBool = AtomicBool::new(false);
static PTT_VK: AtomicU32 = AtomicU32::new(0xA5); // VK_RMENU
static PTT_DOWN: AtomicBool = AtomicBool::new(false);
static GLOBAL_HOTKEYS: AtomicBool = AtomicBool::new(true);
static CAPTURE_MODE: AtomicBool = AtomicBool::new(false);
static CTRL_DOWN: AtomicBool = AtomicBool::new(false);
static SHIFT_DOWN: AtomicBool = AtomicBool::new(false);
static STARTED: Mutex<bool> = Mutex::new(false);

pub fn update_settings(global_hotkeys: bool, ptt_enabled: bool, ptt_vk: u32) {
    GLOBAL_HOTKEYS.store(global_hotkeys, Ordering::SeqCst);
    PTT_VK.store(ptt_vk, Ordering::SeqCst);
    let was_enabled = PTT_ENABLED.swap(ptt_enabled, Ordering::SeqCst);
    if (!ptt_enabled && was_enabled) && PTT_DOWN.swap(false, Ordering::SeqCst) {
        emit(HotkeyEvent::PttChanged(false));
    }
}

pub fn begin_capture_ptt() {
    CAPTURE_MODE.store(true, Ordering::SeqCst);
}

pub fn cancel_capture_ptt() {
    CAPTURE_MODE.store(false, Ordering::SeqCst);
}

fn emit(ev: HotkeyEvent) {
    if let Some(cb) = CALLBACK.get() {
        cb(ev);
    }
}

pub fn vk_label(vk: u32) -> String {
    match vk {
        0x04 => "Middle Mouse".into(),
        0x05 => "Mouse 4 (Back)".into(),
        0x06 => "Mouse 5 (Forward)".into(),
        0x08 => "Backspace".into(),
        0x09 => "Tab".into(),
        0x14 => "Caps Lock".into(),
        0x20 => "Space".into(),
        0xA0 => "Left Shift".into(),
        0xA1 => "Right Shift".into(),
        0xA2 => "Left Ctrl".into(),
        0xA3 => "Right Ctrl".into(),
        0xA4 => "Left Alt".into(),
        0xA5 => "Right Alt".into(),
        0xC0 => "` (Tilde)".into(),
        0x30..=0x39 => ((vk as u8) as char).to_string(),
        0x41..=0x5A => ((vk as u8) as char).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0x60..=0x69 => format!("Numpad {}", vk - 0x60),
        _ => format!("Key 0x{vk:02X}"),
    }
}

pub fn start(callback: impl Fn(HotkeyEvent) + Send + Sync + 'static) {
    let mut started = STARTED.lock().unwrap();
    if *started {
        return;
    }
    *started = true;
    let _ = CALLBACK.set(Box::new(callback));

    #[cfg(windows)]
    std::thread::Builder::new()
        .name("noise-hotkeys".into())
        .spawn(run_windows_hook_loop)
        .expect("failed to spawn hotkey hook thread");
}

#[cfg(windows)]
fn run_windows_hook_loop() {
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetMessageW, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT,
        SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL,
        WM_KEYDOWN, WM_KEYUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
        WM_XBUTTONDOWN, WM_XBUTTONUP,
    };

    unsafe extern "system" fn kb_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code >= 0 {
            let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
            let vk = info.vkCode;
            let msg = wparam.0 as u32;
            let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;

            if matches!(vk, 0xA2 | 0xA3 | 0x11) {
                CTRL_DOWN.store(is_down, Ordering::Relaxed);
            } else if matches!(vk, 0xA0 | 0xA1 | 0x10) {
                SHIFT_DOWN.store(is_down, Ordering::Relaxed);
            }

            if is_down && CAPTURE_MODE.load(Ordering::SeqCst) {
                // Escape cancels key capture; any other key binds PTT.
                if vk == 0x1B {
                    CAPTURE_MODE.store(false, Ordering::SeqCst);
                } else {
                    CAPTURE_MODE.store(false, Ordering::SeqCst);
                    emit(HotkeyEvent::CapturedPttKey {
                        vk,
                        label: vk_label(vk),
                    });
                }
                return unsafe { CallNextHookEx(None, code, wparam, lparam) };
            }

            if PTT_ENABLED.load(Ordering::Relaxed) && vk == PTT_VK.load(Ordering::Relaxed) {
                if is_down && !PTT_DOWN.swap(true, Ordering::SeqCst) {
                    emit(HotkeyEvent::PttChanged(true));
                } else if is_up && PTT_DOWN.swap(false, Ordering::SeqCst) {
                    emit(HotkeyEvent::PttChanged(false));
                }
            }

            if is_down
                && GLOBAL_HOTKEYS.load(Ordering::Relaxed)
                && CTRL_DOWN.load(Ordering::Relaxed)
                && SHIFT_DOWN.load(Ordering::Relaxed)
            {
                if vk == 0x4D {
                    // Ctrl+Shift+M -> toggle mute
                    emit(HotkeyEvent::ToggleMute);
                } else if vk == 0x44 {
                    // Ctrl+Shift+D -> toggle deafen
                    emit(HotkeyEvent::ToggleDeafen);
                }
            }
        }
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }

    unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code >= 0 {
            let msg = wparam.0 as u32;
            let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
            let (vk_opt, is_down) = match msg {
                WM_MBUTTONDOWN => (Some(0x04u32), true),
                WM_MBUTTONUP => (Some(0x04u32), false),
                WM_XBUTTONDOWN => {
                    let xbtn = (info.mouseData >> 16) & 0xFFFF;
                    (if xbtn == 1 { Some(0x05u32) } else if xbtn == 2 { Some(0x06u32) } else { None }, true)
                }
                WM_XBUTTONUP => {
                    let xbtn = (info.mouseData >> 16) & 0xFFFF;
                    (if xbtn == 1 { Some(0x05u32) } else if xbtn == 2 { Some(0x06u32) } else { None }, false)
                }
                _ => (None, false),
            };
            if let Some(vk) = vk_opt {
                if is_down && CAPTURE_MODE.load(Ordering::SeqCst) {
                    CAPTURE_MODE.store(false, Ordering::SeqCst);
                    emit(HotkeyEvent::CapturedPttKey {
                        vk,
                        label: vk_label(vk),
                    });
                } else if PTT_ENABLED.load(Ordering::Relaxed)
                    && vk == PTT_VK.load(Ordering::Relaxed)
                {
                    if is_down && !PTT_DOWN.swap(true, Ordering::SeqCst) {
                        emit(HotkeyEvent::PttChanged(true));
                    } else if !is_down && PTT_DOWN.swap(false, Ordering::SeqCst) {
                        emit(HotkeyEvent::PttChanged(false));
                    }
                }
            }
        }
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }

    unsafe {
        let kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_proc), None, 0).ok();
        let ms = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0).ok();
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if let Some(h) = kb {
            let _ = UnhookWindowsHookEx(h);
        }
        if let Some(h) = ms {
            let _ = UnhookWindowsHookEx(h);
        }
    }
}
