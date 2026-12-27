//! Sub-millisecond global Push-to-Talk (keyboard + Mouse 4/5/Middle) and global
//! Mute/Deafen hotkeys via Win32 `WH_KEYBOARD_LL` + `WH_MOUSE_LL` hooks.
//! Works reliably inside fullscreen games with zero polling lag.
//!
//! Mute and deafen are rebindable combinations (WP9 desktop contract):
//! `setPrefs` takes `muteVk`/`muteMods`/`deafenVk`/`deafenMods`, refuses a
//! binding [`check_bindings`] rejects (the hook needs no `RegisterHotKey`, so
//! these checks are where a binding can fail), and `captureHotkey` records a
//! combination. Modifier bits: [`MOD_CTRL`], [`MOD_SHIFT`], [`MOD_ALT`],
//! [`MOD_WIN`]; a combination fires on exactly its modifiers.

use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, AtomicIsize, AtomicU8, AtomicU32, Ordering},
};

use super::config::DesktopPrefs;

pub const MOD_CTRL: u32 = 1;
pub const MOD_SHIFT: u32 = 2;
pub const MOD_ALT: u32 = 4;
pub const MOD_WIN: u32 = 8;
const MOD_ALL: u32 = MOD_CTRL | MOD_SHIFT | MOD_ALT | MOD_WIN;

#[derive(Clone, Debug)]
pub enum HotkeyEvent {
    PttChanged(bool),
    ToggleMute,
    ToggleDeafen,
    CapturedPttKey { vk: u32, label: String },
    /// A `captureHotkey` combination: a key and the modifiers held with it.
    CapturedHotkey { vk: u32, mods: u32, label: String },
    /// Escape ended a `captureHotkey` without a key.
    CaptureCancelled,
}

type Callback = Box<dyn Fn(HotkeyEvent) + Send + Sync + 'static>;

pub(super) const CAPTURE_NONE: u8 = 0;
pub(super) const CAPTURE_PTT: u8 = 1;
pub(super) const CAPTURE_COMBO: u8 = 2;
pub(super) const CAPTURE_KEY: u8 = 3;

static CALLBACK: OnceLock<Callback> = OnceLock::new();
static PTT_ENABLED: AtomicBool = AtomicBool::new(false);
static PTT_VK: AtomicU32 = AtomicU32::new(0xA5); // VK_RMENU
static PTT_DOWN: AtomicBool = AtomicBool::new(false);
static GLOBAL_HOTKEYS: AtomicBool = AtomicBool::new(true);
static CAPTURE_MODE: AtomicU8 = AtomicU8::new(CAPTURE_NONE);
/// Held modifier keys, one bit per physical key (left and right apart), so
/// releasing one side keeps a modifier held while the other side is down.
static KEYS_DOWN: AtomicU32 = AtomicU32::new(0);
/// Whether the keyboard hook is installed ([`keyboard_hook`]).
static KEYBOARD_HOOK: AtomicU8 = AtomicU8::new(HOOK_PENDING);
/// Whether the mouse hook is installed: mouse push to talk works without
/// the keyboard hook ([`ptt_capture_hook`]).
static MOUSE_HOOK: AtomicU8 = AtomicU8::new(HOOK_PENDING);
const HOOK_PENDING: u8 = 0;
const HOOK_ON: u8 = 1;
const HOOK_FAILED: u8 = 2;
/// Packed combinations (`vk | mods << 16`); Ctrl Shift M and Ctrl Shift D.
static MUTE_COMBO: AtomicU32 = AtomicU32::new(pack(DEFAULT_MUTE));
static DEAFEN_COMBO: AtomicU32 = AtomicU32::new(pack(DEFAULT_DEAFEN));
/// Main Noise window handle: key capture only runs while this window is
/// visible and in the foreground, so a page cannot capture keystrokes typed
/// into other applications.
static CAPTURE_HWND: AtomicIsize = AtomicIsize::new(0);
static HOOK_THREAD_ID: AtomicU32 = AtomicU32::new(0);
static HOOK_THREAD: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);
static STARTED: Mutex<bool> = Mutex::new(false);
/// The key of the mute or deafen combination that last fired, until it is
/// released: holding the combination toggles once, not at every auto-repeat.
static COMBO_HELD: AtomicU32 = AtomicU32::new(0);

/// Register the Noise main window handle for foreground-only key capture.
pub fn set_capture_window(hwnd: isize) {
    CAPTURE_HWND.store(hwnd, Ordering::SeqCst);
}

/// A key and its modifier bits.
pub type Combo = (u32, u32);
pub const DEFAULT_MUTE: Combo = (0x4D, MOD_CTRL | MOD_SHIFT);
pub const DEFAULT_DEAFEN: Combo = (0x44, MOD_CTRL | MOD_SHIFT);

const fn pack((vk, mods): Combo) -> u32 {
    (vk & 0xFFFF) | (mods << 16)
}

fn unpack(packed: u32) -> Combo {
    (packed & 0xFFFF, packed >> 16)
}

pub fn update_settings(prefs: &DesktopPrefs) {
    GLOBAL_HOTKEYS.store(prefs.global_hotkeys, Ordering::SeqCst);
    PTT_VK.store(prefs.ptt_vk, Ordering::SeqCst);
    MUTE_COMBO.store(pack((prefs.mute_vk, prefs.mute_mods)), Ordering::SeqCst);
    DEAFEN_COMBO.store(pack((prefs.deafen_vk, prefs.deafen_mods)), Ordering::SeqCst);
    let was_enabled = PTT_ENABLED.swap(prefs.ptt_enabled, Ordering::SeqCst);
    if (!prefs.ptt_enabled && was_enabled) && PTT_DOWN.swap(false, Ordering::SeqCst) {
        emit(HotkeyEvent::PttChanged(false));
    }
}

pub fn begin_capture_ptt() {
    CAPTURE_MODE.store(CAPTURE_PTT, Ordering::SeqCst);
}

/// Cancel any active key capture (`capturePttKey` or `captureHotkey`).
pub fn cancel_capture_ptt() {
    CAPTURE_MODE.store(CAPTURE_NONE, Ordering::SeqCst);
}

#[cfg(test)]
pub(super) fn capture_mode() -> u8 {
    CAPTURE_MODE.load(Ordering::SeqCst)
}

/// Record the next key with the modifiers held (`allow_modifiers`), or the
/// next non-modifier key alone. Escape without modifiers cancels.
pub fn begin_capture_hotkey(allow_modifiers: bool) {
    let mode = if allow_modifiers { CAPTURE_COMBO } else { CAPTURE_KEY };
    CAPTURE_MODE.store(mode, Ordering::SeqCst);
}

fn emit(ev: HotkeyEvent) {
    if let Some(cb) = CALLBACK.get() {
        cb(ev);
    }
}

/// The `MOD_*` bit of a modifier key, or `None` for any other key.
pub fn modifier_bit(vk: u32) -> Option<u32> {
    match vk {
        0x11 | 0xA2 | 0xA3 => Some(MOD_CTRL),
        0x10 | 0xA0 | 0xA1 => Some(MOD_SHIFT),
        0x12 | 0xA4 | 0xA5 => Some(MOD_ALT),
        0x5B | 0x5C => Some(MOD_WIN),
        _ => None,
    }
}

/// The bit of one physical modifier key in [`KEYS_DOWN`], or `None`.
fn modifier_key(vk: u32) -> Option<u32> {
    const KEYS: [u32; 11] = [0xA2, 0xA3, 0x11, 0xA0, 0xA1, 0x10, 0xA4, 0xA5, 0x12, 0x5B, 0x5C];
    KEYS.iter().position(|&k| k == vk).map(|i| 1 << i)
}

/// `keys` after a key event: a modifier key going down or up sets or clears
/// its own bit only.
fn track_key(keys: u32, vk: u32, down: bool, up: bool) -> u32 {
    match modifier_key(vk) {
        Some(bit) if down => keys | bit,
        Some(bit) if up => keys & !bit,
        _ => keys,
    }
}

/// The `MOD_*` bits held, from the physical keys held.
fn held_mods(keys: u32) -> u32 {
    let held = |vks: &[u32]| vks.iter().any(|&vk| modifier_key(vk).is_some_and(|bit| keys & bit != 0));
    let mut mods = 0;
    for (bit, vks) in [
        (MOD_CTRL, &[0xA2, 0xA3, 0x11][..]),
        (MOD_SHIFT, &[0xA0, 0xA1, 0x10][..]),
        (MOD_ALT, &[0xA4, 0xA5, 0x12][..]),
        (MOD_WIN, &[0x5B, 0x5C][..]),
    ] {
        if held(vks) {
            mods |= bit;
        }
    }
    mods
}

/// The global action a key press (`vk` with `mods` held) asks for.
fn hotkey_for(vk: u32, mods: u32, mute: Combo, deafen: Combo) -> Option<HotkeyEvent> {
    if combo_matches(mute, vk, mods) {
        Some(HotkeyEvent::ToggleMute)
    } else if combo_matches(deafen, vk, mods) {
        Some(HotkeyEvent::ToggleDeafen)
    } else {
        None
    }
}

/// A key event for the held-combination guard: `held` is the key of the
/// combination that fired last (0: none), `matched` whether this key press
/// is a mute or deafen combination. Returns the new `held` and whether to
/// fire: a combination fires on its first press and not again until its key
/// is released (auto-repeat sends more presses).
fn combo_step(held: u32, vk: u32, up: bool, matched: bool) -> (u32, bool) {
    if up {
        return (if held == vk { 0 } else { held }, false);
    }
    if !matched {
        return (held, false);
    }
    (vk, held != vk)
}

/// Whether global keys can work: the keyboard hook is installed. The
/// bridge refuses a rebind or key capture with this reason when they cannot.
pub fn keyboard_hook() -> Result<(), String> {
    hook_result(KEYBOARD_HOOK.load(Ordering::SeqCst))
}

fn hook_result(keyboard: u8) -> Result<(), String> {
    match keyboard {
        HOOK_ON => Ok(()),
        HOOK_FAILED => Err("Couldn’t enable global keys. Restart Noise and try again.".into()),
        _ => Err("Global keys aren’t active yet.".into()),
    }
}

/// Whether push-to-talk capture can record anything: a key needs the
/// keyboard hook, a mouse button the mouse hook. Refused (with the keyboard
/// hook's reason) only when neither is installed.
pub fn ptt_capture_hook() -> Result<(), String> {
    ptt_capture_from(KEYBOARD_HOOK.load(Ordering::SeqCst), MOUSE_HOOK.load(Ordering::SeqCst))
}

fn ptt_capture_from(keyboard: u8, mouse: u8) -> Result<(), String> {
    if mouse == HOOK_ON { Ok(()) } else { hook_result(keyboard) }
}

/// Whether a key press with `mods` held is `combo`: the key, and exactly
/// its modifiers (Ctrl Shift Alt M is not Ctrl Shift M).
pub fn combo_matches(combo: Combo, vk: u32, mods: u32) -> bool {
    combo.0 == vk && combo.1 == mods & MOD_ALL
}

/// "Ctrl Shift M": the modifiers in a fixed order, then the key.
pub fn combo_label((vk, mods): Combo) -> String {
    let mut parts: Vec<String> = [(MOD_CTRL, "Ctrl"), (MOD_SHIFT, "Shift"), (MOD_ALT, "Alt"), (MOD_WIN, "Win")]
        .into_iter()
        .filter(|(bit, _)| mods & bit != 0)
        .map(|(_, name)| name.to_owned())
        .collect();
    parts.push(vk_label(vk));
    parts.join(" ")
}

/// Why a global mute or deafen binding cannot be used, if it cannot: a
/// mouse button, a modifier alone or Escape is not a key for it; it needs
/// Ctrl, Alt or Win (Shift alone would fire while typing); the two need
/// different combinations; and neither may use the push to talk key while
/// push to talk is on.
pub fn check_bindings(mute: Combo, deafen: Combo, ptt: Option<u32>) -> Result<(), String> {
    for (what, combo) in [("mute", mute), ("deafen", deafen)] {
        let (vk, mods) = combo;
        if !(0x07..=0xFE).contains(&vk) || matches!(vk, 0x07 | 0x0A | 0x0B | 0x1B) || modifier_bit(vk).is_some() {
            return Err(format!("{} can’t be the global {what} key.", vk_label(vk)));
        }
        if mods & !MOD_ALL != 0 || mods & (MOD_CTRL | MOD_ALT | MOD_WIN) == 0 {
            return Err(format!(
                "The global {what} key needs Ctrl, Alt or Win ({} would trigger while you type).",
                combo_label(combo)
            ));
        }
        if ptt == Some(vk) {
            return Err(format!("{} is the Push-to-talk key.", vk_label(vk)));
        }
    }
    if mute == deafen {
        return Err(format!("{} is already the global mute key.", combo_label(mute)));
    }
    Ok(())
}

pub fn vk_label(vk: u32) -> String {
    match vk {
        0x04 => "Middle Mouse".into(),
        0x05 => "Mouse 4 (Back)".into(),
        0x06 => "Mouse 5 (Forward)".into(),
        0x08 => "Backspace".into(),
        0x09 => "Tab".into(),
        0x14 => "Caps Lock".into(),
        0x1B => "Escape".into(),
        0x20 => "Space".into(),
        0xA0 => "Left Shift".into(),
        0xA1 => "Right Shift".into(),
        0xA2 => "Left Ctrl".into(),
        0xA3 => "Right Ctrl".into(),
        0xA4 => "Left Alt".into(),
        0xA5 => "Right Alt".into(),
        0xC0 => "` (Tilde)".into(),
        0x30..=0x39 | 0x41..=0x5A => ((vk as u8) as char).to_string(),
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

    // The hook thread reports whether the keyboard hook installed; wait
    // briefly for it so `setPrefs` can say so from the first call.
    let (installed, result) = std::sync::mpsc::channel::<()>();
    let handle = std::thread::Builder::new()
        .name("noise-hotkeys".into())
        .spawn(move || run_windows_hook_loop(&installed))
        .expect("failed to spawn hotkey hook thread");
    *HOOK_THREAD.lock().unwrap() = Some(handle);
    let _ = result.recv_timeout(std::time::Duration::from_secs(2));
}

/// Stop the global hook thread and unhook `WH_KEYBOARD_LL` / `WH_MOUSE_LL`.
/// Safe to call multiple times or if `start` was never called.
pub fn stop() {
    cancel_capture_ptt();
    CAPTURE_HWND.store(0, Ordering::SeqCst);
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
    let tid = HOOK_THREAD_ID.swap(0, Ordering::SeqCst);
    if tid != 0 {
        // SAFETY: posting WM_QUIT to our own hotkey message-loop thread.
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
    if let Some(handle) = HOOK_THREAD.lock().unwrap().take() {
        let _ = handle.join();
    }
}

/// Read the push to talk key's physical state and bring the hook's held
/// state in line with it (rc.3 F-02). While Noise is in front the hook may
/// miss the key's press or release, which the page reports instead: a hold
/// the hook still thinks is on, with the key up, ends here (`PttChanged`
/// false); a key the page holds is marked held, so the hook's later release
/// (Noise in the background) ends the hold. Returns whether the key is down.
pub fn resync_ptt() -> bool {
    if !PTT_ENABLED.load(Ordering::Relaxed) {
        return false;
    }
    let down = key_down(PTT_VK.load(Ordering::Relaxed));
    if PTT_DOWN.swap(down, Ordering::SeqCst) && !down {
        emit(HotkeyEvent::PttChanged(false));
    }
    down
}

/// Whether key (or mouse button) `vk` is physically down now.
pub fn key_down(vk: u32) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    // SAFETY: a query of the asynchronous key state; no handles involved.
    vk != 0 && (unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000) != 0
}

/// Whether key capture is permitted for this input event: the Noise window
/// must be visible, not minimised, and in the foreground.
fn capture_window_is_foreground() -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, IsIconic, IsWindowVisible,
    };
    let raw = CAPTURE_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        return false;
    }
    let hwnd = HWND(raw as *mut _);
    // SAFETY: queries on our own top-level window handle.
    unsafe {
        GetForegroundWindow() == hwnd
            && IsWindowVisible(hwnd).as_bool()
            && !IsIconic(hwnd).as_bool()
    }
}

/// A key press during capture, gated on whether Noise is in the foreground.
/// When another window has focus, capture cancels immediately without
/// returning the pressed key to the page.
fn capture_press_for_window(mode: u8, vk: u32, mods: u32, focused: bool) -> Step {
    if !focused {
        return Step::End(Some(HotkeyEvent::CaptureCancelled));
    }
    capture_press(mode, vk, mods)
}

/// What a key press does to a capture.
#[derive(Debug)]
enum Step {
    /// A modifier on its way to a combination: keep capturing.
    Keep,
    /// The capture ends, with the event to send (none for a push to talk
    /// capture Escape cancelled, as before).
    End(Option<HotkeyEvent>),
}

/// A key press (`vk`, with `mods` held) during a capture in `mode`.
fn capture_press(mode: u8, vk: u32, mods: u32) -> Step {
    match mode {
        CAPTURE_PTT if vk == 0x1B => Step::End(None),
        CAPTURE_PTT => Step::End(Some(HotkeyEvent::CapturedPttKey { vk, label: vk_label(vk) })),
        CAPTURE_COMBO | CAPTURE_KEY if modifier_bit(vk).is_some() => Step::Keep,
        CAPTURE_COMBO | CAPTURE_KEY if vk == 0x1B && (mode == CAPTURE_KEY || mods & MOD_ALL == 0) => {
            Step::End(Some(HotkeyEvent::CaptureCancelled))
        }
        CAPTURE_COMBO | CAPTURE_KEY => {
            let mods = if mode == CAPTURE_COMBO { mods & MOD_ALL } else { 0 };
            Step::End(Some(HotkeyEvent::CapturedHotkey { vk, mods, label: combo_label((vk, mods)) }))
        }
        _ => Step::End(None),
    }
}

fn run_windows_hook_loop(installed: &std::sync::mpsc::Sender<()>) {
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

            // The transition `a_modifier_stays_held_while_either_side_is_down` tests.
            let _ = KEYS_DOWN.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |keys| {
                Some(track_key(keys, vk, is_down, is_up))
            });
            let mods = held_mods(KEYS_DOWN.load(Ordering::Relaxed));

            let mode = CAPTURE_MODE.load(Ordering::SeqCst);
            if is_down && mode != CAPTURE_NONE {
                let focused = capture_window_is_foreground();
                if let Step::End(event) = capture_press_for_window(mode, vk, mods, focused) {
                    CAPTURE_MODE.store(CAPTURE_NONE, Ordering::SeqCst);
                    if let Some(event) = event {
                        emit(event);
                    }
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

            let event = (is_down && GLOBAL_HOTKEYS.load(Ordering::Relaxed))
                .then(|| {
                    hotkey_for(
                        vk,
                        mods,
                        unpack(MUTE_COMBO.load(Ordering::Relaxed)),
                        unpack(DEAFEN_COMBO.load(Ordering::Relaxed)),
                    )
                })
                .flatten();
            let (held, fire) = combo_step(COMBO_HELD.load(Ordering::Relaxed), vk, is_up, event.is_some());
            COMBO_HELD.store(held, Ordering::Relaxed);
            if fire && let Some(event) = event {
                emit(event);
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
                if is_down && CAPTURE_MODE.load(Ordering::SeqCst) == CAPTURE_PTT {
                    CAPTURE_MODE.store(CAPTURE_NONE, Ordering::SeqCst);
                    if capture_window_is_foreground() {
                        emit(HotkeyEvent::CapturedPttKey {
                            vk,
                            label: vk_label(vk),
                        });
                    } else {
                        emit(HotkeyEvent::CaptureCancelled);
                    }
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
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::{PM_NOREMOVE, PeekMessageW};
        // Ensure the thread message queue exists before signalling `installed`
        // so `PostThreadMessageW(tid, WM_QUIT, ...)` from `stop()` never races.
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        HOOK_THREAD_ID.store(GetCurrentThreadId(), Ordering::SeqCst);
        let kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_proc), None, 0).ok();
        let ms = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0).ok();
        KEYBOARD_HOOK.store(if kb.is_some() { HOOK_ON } else { HOOK_FAILED }, Ordering::SeqCst);
        MOUSE_HOOK.store(if ms.is_some() { HOOK_ON } else { HOOK_FAILED }, Ordering::SeqCst);
        let _ = installed.send(());
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        HOOK_THREAD_ID.store(0, Ordering::SeqCst);
        if let Some(h) = kb {
            let _ = UnhookWindowsHookEx(h);
        }
        if let Some(h) = ms {
            let _ = UnhookWindowsHookEx(h);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combinations_fire_on_exactly_their_modifiers() {
        let mute = DEFAULT_MUTE;
        assert!(combo_matches(mute, 0x4D, MOD_CTRL | MOD_SHIFT));
        assert!(!combo_matches(mute, 0x4D, MOD_CTRL), "Ctrl M is not Ctrl Shift M");
        assert!(!combo_matches(mute, 0x4D, MOD_CTRL | MOD_SHIFT | MOD_ALT), "nor Ctrl Shift Alt M");
        assert!(!combo_matches(mute, 0x44, MOD_CTRL | MOD_SHIFT));
        let rebound = (0x75, MOD_ALT);
        assert!(combo_matches(rebound, 0x75, MOD_ALT));
        assert!(!combo_matches(rebound, 0x4D, MOD_CTRL | MOD_SHIFT), "the old key is free");
        let packed = pack((0x44, MOD_CTRL | MOD_WIN));
        assert_eq!(unpack(packed), (0x44, MOD_CTRL | MOD_WIN));
    }

    /// WP14 round 2 (blocker 8). Left and right modifier keys are held
    /// apart: releasing one side keeps the modifier held while the other
    /// side is down, and the bound key still dispatches.
    #[test]
    fn a_modifier_stays_held_while_either_side_is_down() {
        let mut keys = 0;
        keys = track_key(keys, 0xA4, true, false); // Left Alt down
        keys = track_key(keys, 0xA5, true, false); // Right Alt down
        keys = track_key(keys, 0xA4, false, true); // Left Alt up
        assert_eq!(held_mods(keys), MOD_ALT, "Right Alt is still down");
        let mute = (0x4D, MOD_ALT);
        assert!(matches!(hotkey_for(0x4D, held_mods(keys), mute, DEFAULT_DEAFEN), Some(HotkeyEvent::ToggleMute)));
        keys = track_key(keys, 0x5C, true, false); // Right Win down
        keys = track_key(keys, 0x5B, false, true); // a stray Left Win up
        assert_eq!(held_mods(keys), MOD_ALT | MOD_WIN);
        keys = track_key(keys, 0xA5, false, true);
        keys = track_key(keys, 0x5C, false, true);
        assert_eq!(held_mods(keys), 0);
        assert!(hotkey_for(0x4D, held_mods(keys), mute, DEFAULT_DEAFEN).is_none());
        // Not a modifier: no change.
        assert_eq!(track_key(7, 0x41, true, false), 7);
    }

    /// WP14 round 2 (blocker 13). The hook thread's install result is
    /// what the bridge sees: a failed install is an error with a reason.
    #[test]
    fn a_failed_keyboard_hook_install_reaches_the_bridge() {
        KEYBOARD_HOOK.store(HOOK_FAILED, Ordering::SeqCst);
        assert!(keyboard_hook().unwrap_err().contains("Couldn’t enable global keys"));
        KEYBOARD_HOOK.store(HOOK_ON, Ordering::SeqCst);
        assert_eq!(keyboard_hook(), Ok(()));
        KEYBOARD_HOOK.store(HOOK_PENDING, Ordering::SeqCst);
        assert!(keyboard_hook().is_err());
    }

    /// Keybinds final review: mouse push to talk is captured by the mouse
    /// hook, so a failed keyboard hook alone does not refuse PTT capture.
    #[test]
    fn ptt_capture_needs_either_hook() {
        assert_eq!(ptt_capture_from(HOOK_FAILED, HOOK_ON), Ok(()));
        assert_eq!(ptt_capture_from(HOOK_ON, HOOK_FAILED), Ok(()));
        assert!(ptt_capture_from(HOOK_FAILED, HOOK_FAILED).unwrap_err().contains("Couldn’t enable global keys"));
        assert!(ptt_capture_from(HOOK_PENDING, HOOK_PENDING).is_err());
    }

    /// rc.3 F-02. Holding a combination toggles once; releasing its key
    /// arms it again; another key's release does not.
    #[test]
    fn a_held_combination_fires_once() {
        let m = 0x4D;
        let (held, fire) = combo_step(0, m, false, true);
        assert!(fire);
        let (held, fire) = combo_step(held, m, false, true); // auto-repeat
        assert!(!fire);
        let (held, _) = combo_step(held, 0x10, true, false); // Shift up
        assert_eq!(held, m);
        assert!(!combo_step(held, m, false, true).1, "still held");
        let (held, _) = combo_step(held, m, true, false);
        assert_eq!(held, 0);
        assert!(combo_step(held, m, false, true).1, "pressed again");
        // A different combination fires while the first is held.
        assert!(combo_step(m, 0x44, false, true).1);
        // A plain key changes nothing.
        assert_eq!(combo_step(m, 0x41, false, false), (m, false));
    }

    #[test]
    fn labels_name_the_modifiers_then_the_key() {
        assert_eq!(combo_label(DEFAULT_MUTE), "Ctrl Shift M");
        assert_eq!(combo_label(DEFAULT_DEAFEN), "Ctrl Shift D");
        assert_eq!(combo_label((0x75, MOD_WIN | MOD_ALT)), "Alt Win F6");
    }

    #[test]
    fn bindings_a_global_key_cannot_use_are_refused() {
        assert_eq!(check_bindings(DEFAULT_MUTE, DEFAULT_DEAFEN, None), Ok(()));
        assert_eq!(check_bindings((0x4D, MOD_ALT), (0x44, MOD_WIN | MOD_SHIFT), Some(0xA5)), Ok(()));
        let refused = |mute, deafen, ptt| check_bindings(mute, deafen, ptt).unwrap_err();
        assert_eq!(refused(DEFAULT_MUTE, DEFAULT_MUTE, None), "Ctrl Shift M is already the global mute key.");
        assert!(refused((0x4D, MOD_SHIFT), DEFAULT_DEAFEN, None).contains("needs Ctrl, Alt or Win"));
        assert!(refused((0x4D, 0), DEFAULT_DEAFEN, None).contains("needs Ctrl, Alt or Win"));
        assert!(refused((0x4D, 0x10 | MOD_CTRL), DEFAULT_DEAFEN, None).contains("needs"));
        assert_eq!(refused((0xA2, MOD_CTRL), DEFAULT_DEAFEN, None), "Left Ctrl can’t be the global mute key.");
        assert_eq!(refused(DEFAULT_MUTE, (0x1B, MOD_CTRL), None), "Escape can’t be the global deafen key.");
        assert!(refused((0x05, MOD_CTRL), DEFAULT_DEAFEN, None).contains("can’t be"));
        assert_eq!(refused(DEFAULT_MUTE, (0x75, MOD_CTRL), Some(0x75)), "F6 is the Push-to-talk key.");
    }

    #[test]
    fn a_capture_records_a_combination_and_escape_cancels_it() {
        assert!(matches!(capture_press(CAPTURE_COMBO, 0xA2, MOD_CTRL), Step::Keep));
        assert!(matches!(capture_press(CAPTURE_COMBO, 0xA0, MOD_CTRL | MOD_SHIFT), Step::Keep));
        match capture_press(CAPTURE_COMBO, 0x4B, MOD_CTRL | MOD_SHIFT) {
            Step::End(Some(HotkeyEvent::CapturedHotkey { vk, mods, label })) => {
                assert_eq!((vk, mods, label.as_str()), (0x4B, MOD_CTRL | MOD_SHIFT, "Ctrl Shift K"));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(capture_press(CAPTURE_COMBO, 0x1B, 0), Step::End(Some(HotkeyEvent::CaptureCancelled))));
        // With modifiers held, Escape is a key like any other.
        assert!(matches!(
            capture_press(CAPTURE_COMBO, 0x1B, MOD_CTRL),
            Step::End(Some(HotkeyEvent::CapturedHotkey { vk: 0x1B, .. }))
        ));
        // Without modifiers allowed, the key alone.
        assert!(matches!(
            capture_press(CAPTURE_KEY, 0x75, MOD_CTRL),
            Step::End(Some(HotkeyEvent::CapturedHotkey { vk: 0x75, mods: 0, .. }))
        ));
        // Push to talk capture is unchanged: any key, Escape cancels silently.
        assert!(matches!(capture_press(CAPTURE_PTT, 0xA5, MOD_ALT), Step::End(Some(HotkeyEvent::CapturedPttKey { vk: 0xA5, .. }))));
        assert!(matches!(capture_press(CAPTURE_PTT, 0x1B, 0), Step::End(None)));
        // When Noise is not the foreground window, capture cancels without leaking the key.
        for mode in [CAPTURE_PTT, CAPTURE_COMBO, CAPTURE_KEY] {
            assert!(matches!(
                capture_press_for_window(mode, 0x41, 0, false),
                Step::End(Some(HotkeyEvent::CaptureCancelled))
            ));
        }
        assert!(matches!(
            capture_press_for_window(CAPTURE_COMBO, 0x4B, MOD_CTRL, true),
            Step::End(Some(HotkeyEvent::CapturedHotkey { vk: 0x4B, mods: MOD_CTRL, .. }))
        ));
    }
}
