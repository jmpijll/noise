#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    #[cfg(all(windows, feature = "windows-desktop"))]
    noise_relay::desktop::run();
}
