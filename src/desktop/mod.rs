//! Native Rust + Microsoft Edge WebView2 desktop shell for Noise on Windows.
//!
//! Replaces the legacy C# 5 WinForms client with a single-codebase GPU-composited
//! UI (`src/browser/`), native Win32 global Push-to-Talk (including Mouse 4/5) and
//! Mute/Deafen hooks, Windows system tray, dark DWM titlebar, single-instance lock,
//! persistent WebView2 profile, and pure-Rust GitHub Releases update checks.

pub mod config;
pub mod hotkeys;
pub mod icon;
mod native_share;
pub mod updater;

use std::{
    borrow::Cow,
    sync::{Arc, Mutex},
};

use serde::Deserialize;
use serde_json::{Value, json};
use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy},
    platform::windows::WindowExtWindows,
    window::{Icon as WindowIcon, WindowBuilder},
};
use tray_icon::{
    Icon as TrayIconImage, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem},
};
use wry::{
    NewWindowResponse, PermissionKind, PermissionResponse, WebContext, WebViewBuilder,
    WebViewBuilderExtWindows, http,
};

use crate::desktop::{
    config::{DesktopConfig, DesktopPrefs, normalize_server_url, set_launch_on_startup, webview_data_dir},
    hotkeys::HotkeyEvent,
    icon::render_noise_icon_rgba,
};

const LAUNCHER_URL: &str = "http://noise.localhost/";
const LAUNCHER_HTML: &str = include_str!("launcher.html");

const BRIDGE_JS: &str = r#"(function () {
  if (window.__noiseDesktop) return;
  let nextId = 1;
  const pending = new Map();
  function invoke(cmd, payload) {
    return new Promise((resolve, reject) => {
      const id = nextId++;
      pending.set(id, { resolve, reject });
      try {
        window.ipc.postMessage(JSON.stringify({ id, cmd, payload: payload || {} }));
      } catch (err) {
        pending.delete(id);
        reject(err);
      }
    });
  }
  window.__noiseDesktop = {
    platform: 'windows',
    invoke,
    getState: () => invoke('getState'),
    startNativeShare: (opts) => invoke('startNativeShare', opts),
    stopNativeShare: () => invoke('stopNativeShare'),
    setPrefs: (prefs) => invoke('setPrefs', prefs),
    openLauncher: () => invoke('openLauncher'),
    openServer: (url, name) => invoke('openServer', { url, name }),
    removeServer: (url) => invoke('removeServer', { url }),
    capturePttKey: () => invoke('capturePttKey'),
    checkUpdates: () => invoke('checkUpdates'),
    openExternal: (url) => invoke('openExternal', { url }),
    reportVoiceState: (state) => {
      try { window.ipc.postMessage(JSON.stringify({ id: 0, cmd: 'reportVoiceState', payload: state || {} })); } catch {}
    },
    __resolve(id, ok, value) {
      const entry = pending.get(id);
      if (!entry) return;
      pending.delete(id);
      if (ok) entry.resolve(value);
      else entry.reject(new Error(typeof value === 'string' ? value : 'Desktop command failed'));
    },
  };
})();"#;

#[derive(Debug)]
enum UserEvent {
    Ipc { origin_url: String, body: String },
    IpcReply { id: u64, ok: bool, value: Value },
    ShareStatus { id: u64, state: &'static str },
    ShareExit(u64),
    Hotkey(HotkeyEvent),
    TrayShow,
    TrayToggleMute,
    TrayToggleDeafen,
    TraySwitchServer,
    TrayExit,
}

#[derive(Deserialize)]
struct IpcMessage {
    #[serde(default)]
    id: u64,
    cmd: String,
    #[serde(default)]
    payload: Value,
}

pub fn run() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--check-config") {
        let cfg = DesktopConfig::load();
        let rgba = render_noise_icon_rgba(32);
        assert_eq!(rgba.len(), 32 * 32 * 4);
        assert!(normalize_server_url("noise.example.com").is_some());
        println!(
            "noise-desktop ok version={} servers={}",
            env!("CARGO_PKG_VERSION"),
            cfg.servers.len()
        );
        return;
    }

    let _instance_guard = match acquire_single_instance() {
        Some(g) => g,
        None => {
            focus_existing_window();
            return;
        }
    };

    let mut config = DesktopConfig::load();
    let cli_target = args.into_iter().find_map(|a| normalize_server_url(&a));
    if let Some((url, name)) = cli_target {
        config.upsert_server(url.clone(), Some(name));
        let _ = config.save();
    }

    let initial_url = config
        .last_server
        .clone()
        .unwrap_or_else(|| LAUNCHER_URL.to_owned());

    let shared_cfg = Arc::new(Mutex::new(config.clone()));
    let pending_capture_id = Arc::new(Mutex::new(None::<u64>));

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    // Start low-level Win32 keyboard + mouse hook thread for instant global PTT & hotkeys.
    hotkeys::update_settings(
        config.prefs.global_hotkeys,
        config.prefs.ptt_enabled,
        config.prefs.ptt_vk,
    );
    {
        let proxy_hk = proxy.clone();
        hotkeys::start(move |ev| {
            let _ = proxy_hk.send_event(UserEvent::Hotkey(ev));
        });
    }

    let rgba64 = render_noise_icon_rgba(64);
    let win_icon = WindowIcon::from_rgba(rgba64, 64, 64).ok();
    let window = WindowBuilder::new()
        .with_title("Noise")
        .with_inner_size(LogicalSize::new(1240.0, 800.0))
        .with_min_inner_size(LogicalSize::new(820.0, 560.0))
        .with_window_icon(win_icon)
        .build(&event_loop)
        .expect("failed to create Noise desktop window");

    enable_dark_titlebar(window.hwnd());

    // System tray menu & icon
    let tray_menu = Menu::new();
    let item_show = MenuItem::new("Show Noise", true, None);
    let item_mute = MenuItem::new("Mute / Unmute Mic (Ctrl+Shift+M)", true, None);
    let item_deafen = MenuItem::new("Deafen / Undeafen (Ctrl+Shift+D)", true, None);
    let item_switch = MenuItem::new("Switch Server…", true, None);
    let item_exit = MenuItem::new("Exit Noise", true, None);
    let _ = tray_menu.append_items(&[
        &item_show,
        &PredefinedMenuItem::separator(),
        &item_mute,
        &item_deafen,
        &item_switch,
        &PredefinedMenuItem::separator(),
        &item_exit,
    ]);

    let id_show: MenuId = item_show.id().clone();
    let id_mute: MenuId = item_mute.id().clone();
    let id_deafen: MenuId = item_deafen.id().clone();
    let id_switch: MenuId = item_switch.id().clone();
    let id_exit: MenuId = item_exit.id().clone();

    let rgba32 = render_noise_icon_rgba(32);
    let tray_icon = TrayIconImage::from_rgba(rgba32, 32, 32)
        .ok()
        .and_then(|img| {
            TrayIconBuilder::new()
                .with_menu(Box::new(tray_menu))
                .with_tooltip("Noise")
                .with_icon(img)
                .build()
                .ok()
        });

    {
        let proxy_menu = proxy.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |ev: MenuEvent| {
            if ev.id == id_show {
                let _ = proxy_menu.send_event(UserEvent::TrayShow);
            } else if ev.id == id_mute {
                let _ = proxy_menu.send_event(UserEvent::TrayToggleMute);
            } else if ev.id == id_deafen {
                let _ = proxy_menu.send_event(UserEvent::TrayToggleDeafen);
            } else if ev.id == id_switch {
                let _ = proxy_menu.send_event(UserEvent::TraySwitchServer);
            } else if ev.id == id_exit {
                let _ = proxy_menu.send_event(UserEvent::TrayExit);
            }
        })));
    }
    {
        let proxy_tray = proxy.clone();
        TrayIconEvent::set_event_handler(Some(move |ev: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
            | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } = ev
            {
                let _ = proxy_tray.send_event(UserEvent::TrayShow);
            }
        }));
    }

    let data_dir = webview_data_dir();
    let _ = std::fs::create_dir_all(&data_dir);
    let mut web_context = WebContext::new(Some(data_dir));

    let proxy_ipc = proxy.clone();
    let webview = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_background_color((20, 21, 24, 255))
        .with_additional_browser_args(
            "--disable-background-timer-throttling --disable-renderer-backgrounding --disable-features=CalculateNativeWinOcclusion --autoplay-policy=no-user-gesture-required",
        )
        .with_custom_protocol("noise".into(), |_id, _req| {
            http::Response::builder()
                .status(200)
                .header(http::header::CONTENT_TYPE, "text/html; charset=utf-8")
                .body(Cow::Borrowed(LAUNCHER_HTML.as_bytes()))
                .unwrap()
        })
        .with_initialization_script(BRIDGE_JS)
        .with_permission_handler(|kind| match kind {
            PermissionKind::Microphone
            | PermissionKind::Camera
            | PermissionKind::ClipboardRead
            | PermissionKind::Notifications
            | PermissionKind::Autoplay
            | PermissionKind::AutomaticDownloads
            | PermissionKind::WindowManagement
            | PermissionKind::Other => PermissionResponse::Allow,
            _ => PermissionResponse::Default,
        })
        .with_new_window_req_handler(|url, _features| {
            if url.starts_with("https://") || url.starts_with("http://") {
                open_external_url(&url);
            }
            NewWindowResponse::Deny
        })
        .with_ipc_handler(move |req: http::Request<String>| {
            let origin_url = req.uri().to_string();
            let body = req.into_body();
            let _ = proxy_ipc.send_event(UserEvent::Ipc { origin_url, body });
        })
        .with_url(&initial_url)
        .build(&window)
        .expect("failed to initialize Edge WebView2 (ensure Microsoft Edge WebView2 Runtime is installed)");

    let mut active_url = initial_url;
    let mut really_exit = false;
    let mut share: Option<native_share::NativeShare> = None;
    let mut next_share_id = 0u64;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                let min_tray = shared_cfg.lock().unwrap().prefs.minimize_to_tray;
                if !really_exit && min_tray && tray_icon.is_some() {
                    window.set_visible(false);
                } else {
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::UserEvent(user_ev) => match user_ev {
                UserEvent::TrayShow => {
                    window.set_visible(true);
                    window.set_minimized(false);
                    window.set_focus();
                }
                UserEvent::TrayToggleMute => {
                    dispatch_window_event(&webview, "noise-desktop-action", &json!({ "action": "toggle-mute" }));
                }
                UserEvent::TrayToggleDeafen => {
                    dispatch_window_event(&webview, "noise-desktop-action", &json!({ "action": "toggle-deafen" }));
                }
                UserEvent::TraySwitchServer => {
                    window.set_visible(true);
                    window.set_minimized(false);
                    window.set_focus();
                    share.take();
                    active_url = LAUNCHER_URL.to_owned();
                    let _ = webview.load_url(LAUNCHER_URL);
                }
                UserEvent::TrayExit => {
                    really_exit = true;
                    *control_flow = ControlFlow::Exit;
                }
                UserEvent::Hotkey(hk) => match hk {
                    HotkeyEvent::PttChanged(pressed) => {
                        dispatch_window_event(
                            &webview,
                            "noise-desktop-ptt",
                            &json!({ "pressed": pressed }),
                        );
                    }
                    HotkeyEvent::ToggleMute => {
                        dispatch_window_event(
                            &webview,
                            "noise-desktop-action",
                            &json!({ "action": "toggle-mute" }),
                        );
                    }
                    HotkeyEvent::ToggleDeafen => {
                        dispatch_window_event(
                            &webview,
                            "noise-desktop-action",
                            &json!({ "action": "toggle-deafen" }),
                        );
                    }
                    HotkeyEvent::CapturedPttKey { vk, label } => {
                        if let Some(id) = pending_capture_id.lock().unwrap().take() {
                            resolve_ipc(&webview, id, true, &json!({ "vk": vk, "label": label }));
                        }
                    }
                },
                UserEvent::ShareStatus { id, state } => {
                    if share.as_ref().is_some_and(|s| s.id == id) {
                        dispatch_window_event(&webview, "noise-desktop-share", &json!({ "shareId": id, "state": state }));
                    }
                }
                UserEvent::ShareExit(id) => {
                    if share.as_ref().is_some_and(|s| s.id == id) {
                        let mut child = share.take().unwrap();
                        let detail = if child.wait() {
                            json!({ "shareId": id, "state": "ended" })
                        } else {
                            json!({ "shareId": id, "state": "error", "message": "Native capture stopped. Check GPU support and the relay connection." })
                        };
                        dispatch_window_event(&webview, "noise-desktop-share", &detail);
                    }
                }
                UserEvent::IpcReply { id, ok, value } => {
                    resolve_ipc(&webview, id, ok, &value);
                }
                UserEvent::Ipc { origin_url, body } => {
                    let Ok(msg) = serde_json::from_str::<IpcMessage>(&body) else {
                        return;
                    };
                    let trusted = shared_cfg.lock().unwrap().is_trusted_origin(&origin_url);
                    if !trusted {
                        if msg.id > 0 {
                            resolve_ipc(&webview, msg.id, false, &json!("Untrusted origin"));
                        }
                        return;
                    }
                    handle_ipc(
                        &msg,
                        &webview,
                        &tray_icon,
                        &shared_cfg,
                        &pending_capture_id,
                        &mut active_url,
                        &origin_url,
                        &mut share,
                        &mut next_share_id,
                        &proxy,
                    );
                }
            },
            Event::LoopDestroyed => { share.take(); }
            _ => {}
        }
        if *control_flow == ControlFlow::Exit {
            share.take();
        }
    });
}

fn handle_ipc(
    msg: &IpcMessage,
    webview: &wry::WebView,
    tray_icon: &Option<tray_icon::TrayIcon>,
    shared_cfg: &Arc<Mutex<DesktopConfig>>,
    pending_capture_id: &Arc<Mutex<Option<u64>>>,
    active_url: &mut String,
    origin_url: &str,
    share: &mut Option<native_share::NativeShare>,
    next_share_id: &mut u64,
    proxy: &EventLoopProxy<UserEvent>,
) {
    match msg.cmd.as_str() {
        "getState" => {
            let cfg = shared_cfg.lock().unwrap().clone();
            resolve_ipc(
                webview,
                msg.id,
                true,
                &json!({
                    "version": env!("CARGO_PKG_VERSION"),
                    "servers": cfg.servers,
                    "activeUrl": active_url,
                    "nativeShareAvailable": native_share::helper().is_some(),
                    "prefs": cfg.prefs,
                }),
            );
        }
        "setPrefs" => {
            let mut cfg = shared_cfg.lock().unwrap();
            apply_partial_prefs(&mut cfg.prefs, &msg.payload);
            set_launch_on_startup(cfg.prefs.launch_on_startup);
            hotkeys::update_settings(
                cfg.prefs.global_hotkeys,
                cfg.prefs.ptt_enabled,
                cfg.prefs.ptt_vk,
            );
            let _ = cfg.save();
            let updated = cfg.prefs.clone();
            drop(cfg);
            dispatch_window_event(webview, "noise-desktop-prefs", &json!(updated));
            resolve_ipc(webview, msg.id, true, &json!(updated));
        }
        "startNativeShare" => {
            if share.is_some() {
                resolve_ipc(
                    webview,
                    msg.id,
                    false,
                    &json!("Native capture is already running"),
                );
                return;
            }
            *next_share_id += 1;
            match native_share::NativeShare::start(
                *next_share_id,
                &msg.payload,
                active_url,
                origin_url,
                proxy.clone(),
            ) {
                Ok(child) => {
                    let id = child.id;
                    *share = Some(child);
                    resolve_ipc(webview, msg.id, true, &json!({ "shareId": id }));
                }
                Err(error) => resolve_ipc(webview, msg.id, false, &json!(error.to_string())),
            }
        }
        "stopNativeShare" => {
            if config::url_origin(origin_url) != config::url_origin(active_url) {
                resolve_ipc(webview, msg.id, false, &json!("Inactive server"));
                return;
            }
            if let Some(child) = share.take() {
                let id = child.id;
                drop(child);
                dispatch_window_event(
                    webview,
                    "noise-desktop-share",
                    &json!({ "shareId": id, "state": "ended" }),
                );
            }
            resolve_ipc(webview, msg.id, true, &json!(true));
        }
        "openLauncher" => {
            share.take();
            *active_url = LAUNCHER_URL.to_owned();
            let _ = webview.load_url(LAUNCHER_URL);
            resolve_ipc(webview, msg.id, true, &json!(true));
        }
        "openServer" => {
            let raw = msg
                .payload
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("");
            let name = msg
                .payload
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned);
            match normalize_server_url(raw) {
                Some((url, default_name)) => {
                    let mut cfg = shared_cfg.lock().unwrap();
                    cfg.upsert_server(url.clone(), name.or(Some(default_name)));
                    let _ = cfg.save();
                    drop(cfg);
                    share.take();
                    *active_url = url.clone();
                    let _ = webview.load_url(&url);
                    resolve_ipc(webview, msg.id, true, &json!({ "url": url }));
                }
                None => {
                    resolve_ipc(
                        webview,
                        msg.id,
                        false,
                        &json!("Enter a valid HTTPS server domain, URL, or invite link."),
                    );
                }
            }
        }
        "removeServer" => {
            let url = msg
                .payload
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("");
            let mut cfg = shared_cfg.lock().unwrap();
            cfg.remove_server(url);
            let _ = cfg.save();
            resolve_ipc(webview, msg.id, true, &json!(true));
        }
        "capturePttKey" => {
            if let Some(prev) = pending_capture_id.lock().unwrap().replace(msg.id) {
                resolve_ipc(webview, prev, false, &json!("Cancelled"));
            }
            hotkeys::begin_capture_ptt();
        }
        "cancelCapturePttKey" => {
            hotkeys::cancel_capture_ptt();
            if let Some(prev) = pending_capture_id.lock().unwrap().take() {
                resolve_ipc(webview, prev, false, &json!("Cancelled"));
            }
            if msg.id > 0 {
                resolve_ipc(webview, msg.id, true, &json!(true));
            }
        }
        "checkUpdates" => {
            let id = msg.id;
            let proxy_bg = proxy.clone();
            std::thread::spawn(move || match updater::check_latest_release_blocking() {
                Ok(status) => {
                    let _ = proxy_bg.send_event(UserEvent::IpcReply {
                        id,
                        ok: true,
                        value: serde_json::to_value(status).unwrap_or(Value::Null),
                    });
                }
                Err(err) => {
                    let _ = proxy_bg.send_event(UserEvent::IpcReply {
                        id,
                        ok: false,
                        value: json!(err.to_string()),
                    });
                }
            });
        }
        "openExternal" => {
            if let Some(url) = msg.payload.get("url").and_then(Value::as_str)
                && (url.starts_with("https://") || url.starts_with("http://"))
            {
                open_external_url(url);
            }
            if msg.id > 0 {
                resolve_ipc(webview, msg.id, true, &json!(true));
            }
        }
        "reportVoiceState" => {
            if let Some(tray) = tray_icon {
                let connected = msg
                    .payload
                    .get("connected")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let muted = msg
                    .payload
                    .get("muted")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let deafened = msg
                    .payload
                    .get("deafened")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let tip = if !connected {
                    "Noise"
                } else if deafened {
                    "Noise — In voice (Deafened)"
                } else if muted {
                    "Noise — In voice (Muted)"
                } else {
                    "Noise — In voice (Live)"
                };
                let _ = tray.set_tooltip(Some(tip));
            }
        }
        _ => {
            if msg.id > 0 {
                resolve_ipc(webview, msg.id, false, &json!("Unknown desktop command"));
            }
        }
    }
}

fn apply_partial_prefs(prefs: &mut DesktopPrefs, patch: &Value) {
    if let Some(v) = patch.get("minimizeToTray").and_then(Value::as_bool) {
        prefs.minimize_to_tray = v;
    }
    if let Some(v) = patch.get("launchOnStartup").and_then(Value::as_bool) {
        prefs.launch_on_startup = v;
    }
    if let Some(v) = patch.get("globalHotkeys").and_then(Value::as_bool) {
        prefs.global_hotkeys = v;
    }
    if let Some(v) = patch.get("pttEnabled").and_then(Value::as_bool) {
        prefs.ptt_enabled = v;
    }
    if let Some(v) = patch.get("pttVk").and_then(Value::as_u64) {
        prefs.ptt_vk = v as u32;
        if patch.get("pttLabel").is_none() {
            prefs.ptt_label = hotkeys::vk_label(prefs.ptt_vk);
        }
    }
    if let Some(v) = patch.get("pttLabel").and_then(Value::as_str)
        && !v.trim().is_empty()
    {
        prefs.ptt_label = v.trim().chars().take(40).collect();
    }
}

fn resolve_ipc(webview: &wry::WebView, id: u64, ok: bool, value: &Value) {
    if id == 0 {
        return;
    }
    let val_json = serde_json::to_string(value).unwrap_or_else(|_| "null".into());
    let script = format!(
        "window.__noiseDesktop && window.__noiseDesktop.__resolve({id}, {ok}, {val_json});"
    );
    let _ = webview.evaluate_script(&script);
}

fn dispatch_window_event(webview: &wry::WebView, name: &str, detail: &Value) {
    let detail_json = serde_json::to_string(detail).unwrap_or_else(|_| "{}".into());
    let script = format!(
        "window.dispatchEvent(new CustomEvent({:?}, {{ detail: {detail_json} }}));",
        name
    );
    let _ = webview.evaluate_script(&script);
}

#[cfg(windows)]
fn enable_dark_titlebar(hwnd_raw: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
    let dark: i32 = 1;
    unsafe {
        let _ = DwmSetWindowAttribute(
            HWND(hwnd_raw as *mut _),
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

#[cfg(not(windows))]
fn enable_dark_titlebar(_hwnd_raw: isize) {}

#[cfg(windows)]
fn open_external_url(url: &str) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{PCWSTR, w};
    let wide: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

#[cfg(not(windows))]
fn open_external_url(_url: &str) {}

#[cfg(windows)]
struct SingleInstanceGuard(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(windows)]
fn acquire_single_instance() -> Option<SingleInstanceGuard> {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::w;
    unsafe {
        let handle = CreateMutexW(None, false, w!("Local\\NoiseDesktopSingleInstance_v1")).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = windows::Win32::Foundation::CloseHandle(handle);
            return None;
        }
        Some(SingleInstanceGuard(handle))
    }
}

#[cfg(windows)]
fn focus_existing_window() {
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, SW_RESTORE, SetForegroundWindow, ShowWindow,
    };
    use windows::core::w;
    unsafe {
        if let Ok(hwnd) = FindWindowW(None, w!("Noise"))
            && !hwnd.0.is_null()
        {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}
