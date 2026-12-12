//! The interactive Windows Graphics Capture picker for `share-native`, and
//! the WinRT apartment guard its caller holds.
use anyhow::Result;
use noise_relay::window_capture::selected::SelectedSource;
use std::time::Duration;
use windows::{
    Win32::{
        Foundation::HWND,
        System::WinRT::RoUninitialize,
        UI::WindowsAndMessaging::*,
    },
    core::w,
};

pub(super) struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}
struct Window(HWND);
impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

pub(super) async fn pick(
    commands: &mut tokio::sync::mpsc::Receiver<String>,
) -> Result<Option<SelectedSource>> {
    // The helper's main thread owns the picker and its parent. The WinForms
    // process remains independently responsive throughout the user's selection.
    let owner = Window(unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!("Noise — Choose a screen or window"),
            WS_OVERLAPPED | WS_CAPTION | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            360,
            64,
            None,
            None,
            None,
            None,
        )?
    });
    unsafe {
        let _ = SetForegroundWindow(owner.0);
    }
    let selection = SelectedSource::pick(owner.0)?;
    tokio::pin!(selection);
    let mut messages = tokio::time::interval(Duration::from_millis(12));
    loop {
        tokio::select! {
            answer = &mut selection => return answer,
            _ = commands.recv() => return Ok(None),
            _ = messages.tick() => unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT { return Ok(None); }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
}
