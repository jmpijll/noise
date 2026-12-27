//! Noise-branded Windows notifications (rc.3 F-10, rc.11 reliability).
//!
//! WebView2's own notification popup names the page's origin ("127.0.0.1:5391")
//! with a blank icon; the desktop shell posts native Windows notifications
//! branded as Noise instead.
//!
//! Primary delivery uses WinRT `Windows.UI.Notifications.ToastNotificationManager`
//! with per-notification opaque click tokens (`noise:v1:p=<nonce>:id=<id>`),
//! per-user AUMID registration under `HKCU\Software\Classes\AppUserModelId`
//! (working for both MSI-installed and portable builds without admin rights),
//! and an in-process COM `INotificationActivationCallback` server so clicks
//! work from both live banners and Windows Notification Center without losing
//! or overwriting earlier notifications' click targets.
//!
//! If WinRT toast delivery is unavailable or fails (for reasons other than the
//! user or system policy disabling notifications), delivery falls back to the
//! system tray icon's `Shell_NotifyIconW(NIM_MODIFY, NIF_INFO)` balloon,
//! clearing any active balloon first so consecutive alerts are not dropped.
//!
//! Verified against `tray-icon 0.27.0` (`src/platform_impl/windows/mod.rs` and
//! `src/counter.rs`):
//! - `COUNTER` starts at `1`; `TrayIcon::with_id("noise", ...)` avoids
//!   `TrayIconId::new_unique()`, so the first tray icon gets `uID = 1`.
//! - `WM_USER_TRAYICON = 6002`.
//! - `tray-icon` uses legacy `NOTIFYICON_VERSION` (never calls `NIM_SETVERSION`),
//!   so `lParam` carries `NIN_BALLOONUSERCLICK` (`0x0405`) in its low word.
//! - `tray-icon 0.27.0` `set_tooltip` omits `apply_guid`, so `guid` stays `None`.

use std::{
    collections::{HashMap, VecDeque},
    ffi::c_void,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Once,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use windows::Foundation::TypedEventHandler;
use windows::Win32::Foundation::{CLASS_E_NOAGGREGATION, E_POINTER, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, CoRegisterClassObject, CoRevokeClassObject, IClassFactory,
    IClassFactory_Impl, REGCLS_MULTIPLEUSE,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
    RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW, RegSetValueExW,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, NIF_INFO, NIIF_INFO, NIIF_NOSOUND, NIIF_RESPECT_QUIET_TIME, NIM_MODIFY,
    NOTIFYICONDATAW, SetCurrentProcessExplicitAppUserModelID, SetWindowSubclass,
    Shell_NotifyIconW,
};
use windows_core::{
    BOOL, GUID, HRESULT, HSTRING, IInspectable, IUnknown, Interface, PCWSTR, Ref, RuntimeName,
    RuntimeType, implement, interface, w,
};

/// Noise's one AppUserModelID, shared by the installed and portable builds so
/// their windows, pinned and Start menu shortcuts group as one taskbar app
/// and their notifications share one entry in Windows settings. The MSI's
/// Start menu shortcut carries the same ID (`desktop/Noise.wxs`,
/// `System.AppUserModel.ID`); a test keeps them equal.
pub const AUMID: &str = "Noise.Desktop";
const AUMID_WIDE: PCWSTR = w!("Noise.Desktop");
/// CLI flag passed in `LocalServer32` when Windows activates Noise from a toast.
pub const TOAST_ACTIVATED_ARG: &str = "--toast-activated";
/// CLI flag the MSI passes when it uninstalls Noise: remove the shared
/// notification registration if, and only if, it belongs to this executable
/// ([`unregister_if_owned`]). Noise must exit right after handling it.
pub const UNREGISTER_ARG: &str = "--unregister-notifications";
/// Dedicated COM CLSID for Noise's `INotificationActivationCallback`.
const ACTIVATOR_CLSID: GUID = GUID::from_u128(0xe9a8_4f2d_5c31_4b6a_9d82_7f1c_3a6b_8e40);
const ACTIVATOR_CLSID_STR: &str = "{E9A84F2D-5C31-4B6A-9D82-7F1C3A6B8E40}";

/// tray-icon 0.27.0's identity for its first icon, and its callback message.
const TRAY_UID: u32 = 1;
const WM_USER_TRAYICON: u32 = 6002;
/// `NIN_BALLOONUSERCLICK` (WM_USER + 5).
const NIN_BALLOONUSERCLICK: u32 = 0x0405;
const SUBCLASS_ID: usize = 0x4e6f_6973;

/// Maximum retained live WinRT toast records (for Notification Center clicks).
const MAX_ACTIVE_TOASTS: usize = 64;

/// Routing stays in this process. A page may only create a channel target.
/// An update click can ask for native review, never grant approval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Channel { origin: String, channel: Option<u64> },
    ReviewUpdate { version: String },
}

/// Parameters for posting a native Windows notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request<'a> {
    pub title: &'a str,
    pub body: &'a str,
    /// Suppress the Windows notification sound (e.g. when Noise already played
    /// its custom voice-invite ringtone).
    pub silent: bool,
    pub target: Option<Target>,
}

/// Outcome of a notification delivery attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// Delivered via WinRT `ToastNotificationManager`.
    Toast,
    /// Delivered via `Shell_NotifyIconW(NIF_INFO)` fallback.
    Balloon,
    /// User or Windows policy explicitly disabled notifications; respected.
    SuppressedByOs,
    /// All available delivery paths failed.
    Failed,
}

impl Delivery {
    pub fn delivered(self) -> bool {
        matches!(self, Self::Toast | Self::Balloon)
    }
}

/// Action decided from a toast activation payload.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ActivationAction {
    /// Matched a live toast from this process run; dispatch its exact target.
    Route(Option<Target>),
    /// Valid launch arg from an earlier Noise process run; restore window only.
    RestoreOnly,
    /// Duplicate activation for an already-handled toast ID, or unrecognized arg.
    Ignore,
}

/// Per-notification click target store (separated between WinRT toasts and the
/// single-slot Win32 balloon fallback).
struct ClickStore<T> {
    run_nonce: u64,
    next_id: u64,
    order: VecDeque<u64>,
    toasts: HashMap<u64, (Option<Target>, Option<T>)>,
    balloon_target: Option<Option<Target>>,
}

impl<T> ClickStore<T> {
    fn new(run_nonce: u64) -> Self {
        Self {
            run_nonce,
            next_id: 1,
            order: VecDeque::new(),
            toasts: HashMap::new(),
            balloon_target: None,
        }
    }

    fn allocate_toast(&mut self, target: Option<Target>) -> (u64, String, Vec<T>) {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let launch = format_launch_arg(self.run_nonce, id);
        self.order.push_back(id);
        self.toasts.insert(id, (target, None));
        let evicted = self.evict_overflow();
        (id, launch, evicted)
    }

    fn attach_handle(&mut self, id: u64, handle: T) -> Option<T> {
        if let Some((_, slot)) = self.toasts.get_mut(&id) {
            slot.replace(handle)
        } else {
            // Already clicked/dismissed synchronously; drop outside lock.
            Some(handle)
        }
    }

    fn remove_toast(&mut self, id: u64) -> Option<(Option<Target>, Option<T>)> {
        let entry = self.toasts.remove(&id)?;
        if let Some(pos) = self.order.iter().position(|&x| x == id) {
            self.order.remove(pos);
        }
        Some(entry)
    }

    /// Handle WinRT `Dismissed`. A `TimedOut` banner may remain in Windows
    /// Notification Center, so its target and handle are kept until clicked or
    /// evicted by the bounded queue.
    fn dismiss_toast(&mut self, id: u64, timed_out: bool) -> Option<T> {
        if timed_out {
            None
        } else {
            self.remove_toast(id).and_then(|(_, h)| h)
        }
    }

    /// Resolve a toast activation argument (`noise:v1:p=<hex>:id=<u64>`), or an
    /// explicit `known_id` from an in-process `ToastNotification::Activated`
    /// callback. Atomically removes the entry so duplicate callbacks (e.g.
    /// `Activated` + COM `INotificationActivationCallback`) fire only once.
    fn activate_toast(&mut self, arg: &str, known_id: Option<u64>) -> (ActivationAction, Option<T>) {
        if let Some((nonce, id)) = parse_launch_arg(arg) {
            if nonce != self.run_nonce {
                return (ActivationAction::RestoreOnly, None);
            }
            return match self.remove_toast(id) {
                Some((target, handle)) => (ActivationAction::Route(target), handle),
                None => (ActivationAction::Ignore, None),
            };
        }
        if let Some(id) = known_id {
            return match self.remove_toast(id) {
                Some((target, handle)) => (ActivationAction::Route(target), handle),
                None => (ActivationAction::Ignore, None),
            };
        }
        if arg.is_empty() {
            (ActivationAction::RestoreOnly, None)
        } else {
            (ActivationAction::Ignore, None)
        }
    }

    fn set_balloon_target(&mut self, target: Option<Target>) {
        self.balloon_target = Some(target);
    }

    fn take_balloon_target(&mut self) -> Option<Target> {
        self.balloon_target.take().flatten()
    }

    fn clear_handles(&mut self) -> Vec<T> {
        let mut out = Vec::new();
        for (_, (_, handle)) in self.toasts.drain() {
            if let Some(h) = handle {
                out.push(h);
            }
        }
        self.order.clear();
        out
    }

    fn evict_overflow(&mut self) -> Vec<T> {
        let mut evicted = Vec::new();
        while self.order.len() > MAX_ACTIVE_TOASTS {
            if let Some(old_id) = self.order.pop_front()
                && let Some((_, Some(handle))) = self.toasts.remove(&old_id)
            {
                evicted.push(handle);
            }
        }
        evicted
    }
}

fn generate_run_nonce() -> u64 {
    static FALLBACK: AtomicU64 = AtomicU64::new(1);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let pid = u64::from(std::process::id());
    let seq = FALLBACK.fetch_add(1, Ordering::Relaxed);
    let mixed = nanos ^ pid.rotate_left(21) ^ seq.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    if mixed == 0 { 1 } else { mixed }
}

fn format_launch_arg(nonce: u64, id: u64) -> String {
    format!("noise:v1:p={nonce:016x}:id={id}")
}

fn parse_launch_arg(arg: &str) -> Option<(u64, u64)> {
    let rest = arg.strip_prefix("noise:v1:p=")?;
    let (nonce_hex, id_str) = rest.split_once(":id=")?;
    if nonce_hex.is_empty() || nonce_hex.len() > 16 || id_str.is_empty() {
        return None;
    }
    let nonce = u64::from_str_radix(nonce_hex, 16).ok()?;
    let id = id_str.parse::<u64>().ok()?;
    Some((nonce, id))
}

/// Sanitize text for XML 1.0: replace ASCII control characters (tabs/newlines)
/// with spaces, drop XML-illegal code points, and escape XML special chars.
fn escape_xml_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        let ch = match ch {
            '\r' | '\n' | '\t' => ' ',
            '\u{0000}'..='\u{001F}' | '\u{007F}' | '\u{FFFE}' | '\u{FFFF}' => continue,
            other => other,
        };
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// Build standard `ToastGeneric` XML with opaque launch payload and optional
/// `<audio silent="true"/>`. Never uses `scenario="incomingCall"` or other
/// focus-stealing directives.
fn build_toast_xml(title: &str, body: &str, launch: &str, silent: bool) -> String {
    let launch_escaped = escape_xml_text(launch);
    let title_escaped = escape_xml_text(title);
    let body_escaped = escape_xml_text(body);
    let audio = if silent {
        r#"<audio silent="true"/>"#
    } else {
        ""
    };
    format!(
        r#"<toast launch="{launch_escaped}"><visual><binding template="ToastGeneric"><text>{title_escaped}</text><text>{body_escaped}</text></binding></visual>{audio}</toast>"#
    )
}

fn format_local_server_command(exe: &Path) -> Option<String> {
    let s = exe.to_str()?;
    if s.is_empty() || s.contains('"') || s.contains('\0') {
        return None;
    }
    Some(format!("\"{s}\" {TOAST_ACTIVATED_ARG}"))
}

/// Whether a `LocalServer32` command names `exe`: one installation (the MSI's
/// folder or a portable copy) may remove the registration only while it is
/// the one Windows would start for a notification click. Paths compare as
/// Windows does, ignoring case, separator style and a `\\?\` prefix.
fn registration_owned_by(registered: &str, exe: &Path) -> bool {
    let Some(rest) = registered.trim_start().strip_prefix('"') else {
        return false;
    };
    let Some((path, _)) = rest.split_once('"') else {
        return false;
    };
    let Some(exe) = exe.to_str() else {
        return false;
    };
    let normal = |p: &str| -> String {
        let p = p.strip_prefix(r"\\?\").unwrap_or(p);
        p.replace('/', "\\").to_lowercase()
    };
    !path.is_empty() && normal(path) == normal(exe)
}

/// What [`unregister_if_owned`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unregistered {
    /// The registration named this executable and was removed.
    Removed,
    /// Nothing was registered.
    NotRegistered,
    /// Another installation (a portable copy, say) owns the registration; it
    /// is left in place for that copy.
    OtherInstall,
    /// The registration could not be read or removed.
    Failed,
}

fn read_hkcu_sz(subkey: &str) -> Result<Option<String>, windows_core::Error> {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
    let key: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = vec![0u16; 2048];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: the buffer and its byte length describe owned memory.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes as *mut u32),
        )
    };
    if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
        return Ok(None);
    }
    status.ok()?;
    let len = (bytes as usize / 2).min(buf.len());
    let value = &buf[..len];
    let end = value.iter().position(|&c| c == 0).unwrap_or(value.len());
    Ok(Some(String::from_utf16_lossy(&value[..end])))
}

fn delete_hkcu_tree(subkey: &str) -> bool {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
    let key: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: a null-terminated subkey of the current user's hive.
    let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr())) };
    status.is_ok() || status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND
}

/// Remove the per-user notification registration (the AUMID entry and the
/// toast COM server) when it names this executable. The MSI runs this on
/// uninstall so Windows is not left with a Noise entry that starts a deleted
/// program. A portable copy that registered itself later keeps its
/// registration; it re-registers on every start in any case.
pub fn unregister_if_owned() -> Unregistered {
    let clsid_key = format!("Software\\Classes\\CLSID\\{ACTIVATOR_CLSID_STR}");
    let server = match read_hkcu_sz(&format!("{clsid_key}\\LocalServer32")) {
        Ok(Some(server)) => server,
        Ok(None) => return Unregistered::NotRegistered,
        Err(e) => {
            super::log::line(
                "notify",
                &format!("could not read the notification registration: {e}"),
            );
            return Unregistered::Failed;
        }
    };
    let Ok(exe) = std::env::current_exe() else {
        return Unregistered::Failed;
    };
    if !registration_owned_by(&server, &exe) {
        super::log::line(
            "notify",
            "notification registration belongs to another Noise copy; kept",
        );
        return Unregistered::OtherInstall;
    }
    let aumid_key = format!("Software\\Classes\\AppUserModelId\\{AUMID}");
    // The activator first: without it the AUMID entry cannot start anything.
    if delete_hkcu_tree(&clsid_key) && delete_hkcu_tree(&aumid_key) {
        Unregistered::Removed
    } else {
        super::log::line("notify", "could not remove the notification registration");
        Unregistered::Failed
    }
}

// ---------------------------------------------------------------------------
// Minimal direct WinRT & COM ABI bindings (zero extra Cargo features/crates).
// All IIDs and vtable slots match Microsoft's Windows SDK / windows 0.62.2.
// ---------------------------------------------------------------------------

#[allow(non_snake_case)]
mod winrt {
    use super::*;
    use windows_core::IUnknown_Vtbl;

    // WinRT `IActivationFactory` (`00000035-0000-0000-C000-000000000046`).
    windows_core::imp::define_interface!(
        IActivationFactory,
        IActivationFactory_Vtbl,
        0x0000_0035_0000_0000_c000_0000_0000_0046
    );
    #[repr(C)]
    #[allow(non_snake_case)]
    pub struct IActivationFactory_Vtbl {
        pub base__: windows_core::IInspectable_Vtbl,
        pub ActivateInstance:
            unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    }

    impl IActivationFactory {
        pub fn activate_instance<T: Interface>(&self) -> windows_core::Result<T> {
            unsafe {
                let mut raw = std::ptr::null_mut();
                (Interface::vtable(self).ActivateInstance)(Interface::as_raw(self), &mut raw).ok()?;
                let inspectable: IInspectable = windows_core::Type::from_abi(raw)?;
                inspectable.cast()
            }
        }
    }

    // `Windows.Data.Xml.Dom.IXmlDocument` (`f7f3a506-1e87-42d6-bcfb-b8c809fa5494`).
    windows_core::imp::define_interface!(
        IXmlDocument,
        IXmlDocument_Vtbl,
        0xf7f3_a506_1e87_42d6_bcfb_b8c8_09fa_5494
    );
    #[repr(C)]
    pub struct IXmlDocument_Vtbl {
        pub base__: windows_core::IInspectable_Vtbl,
    }

    // `Windows.Data.Xml.Dom.IXmlDocumentIO` (`6cd0e74e-ee65-4489-9ebf-ca43e87ba637`).
    windows_core::imp::define_interface!(
        IXmlDocumentIO,
        IXmlDocumentIO_Vtbl,
        0x6cd0_e74e_ee65_4489_9ebf_ca43_e87b_a637
    );
    #[repr(C)]
    #[allow(non_snake_case)]
    pub struct IXmlDocumentIO_Vtbl {
        pub base__: windows_core::IInspectable_Vtbl,
        pub LoadXml: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
        pub LoadXmlWithSettings:
            unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT,
        pub SaveToFileAsync:
            unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT,
    }

    #[repr(transparent)]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct XmlDocument(IUnknown);
    windows_core::imp::interface_hierarchy!(XmlDocument, IUnknown, IInspectable);
    unsafe impl Interface for XmlDocument {
        type Vtable = IXmlDocument_Vtbl;
        const IID: GUID = IXmlDocument::IID;
    }
    impl RuntimeName for XmlDocument {
        const NAME: &'static str = "Windows.Data.Xml.Dom.XmlDocument";
    }
    impl XmlDocument {
        pub fn from_xml(xml: &str) -> windows_core::Result<Self> {
            let factory: IActivationFactory = windows_core::factory::<Self, IActivationFactory>()?;
            let doc: Self = factory.activate_instance()?;
            let io: IXmlDocumentIO = doc.cast()?;
            let wide = HSTRING::from(xml);
            unsafe {
                (Interface::vtable(&io).LoadXml)(
                    Interface::as_raw(&io),
                    std::mem::transmute_copy(&wide),
                )
                .ok()?;
            }
            Ok(doc)
        }
    }

    /// `Windows.UI.Notifications.NotificationSetting`.
    #[repr(transparent)]
    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub struct NotificationSetting(pub i32);
    impl NotificationSetting {
        pub const ENABLED: Self = Self(0);
        pub const DISABLED_FOR_APPLICATION: Self = Self(1);
        pub const DISABLED_FOR_USER: Self = Self(2);
        pub const DISABLED_BY_GROUP_POLICY: Self = Self(3);
        pub const DISABLED_BY_MANIFEST: Self = Self(4);
    }

    /// `Windows.UI.Notifications.ToastDismissalReason`.
    #[repr(transparent)]
    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub struct ToastDismissalReason(pub i32);
    impl ToastDismissalReason {
        pub const USER_CANCELED: Self = Self(0);
        pub const APPLICATION_HIDDEN: Self = Self(1);
        pub const TIMED_OUT: Self = Self(2);
    }

    // `Windows.UI.Notifications.IToastActivatedEventArgs`.
    windows_core::imp::define_interface!(
        IToastActivatedEventArgs,
        IToastActivatedEventArgs_Vtbl,
        0xe3bf_92f3_c197_436f_8265_0625_824f_8dac
    );
    #[repr(C)]
    #[allow(non_snake_case)]
    pub struct IToastActivatedEventArgs_Vtbl {
        pub base__: windows_core::IInspectable_Vtbl,
        pub Arguments: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    }
    impl IToastActivatedEventArgs {
        pub fn arguments(&self) -> windows_core::Result<HSTRING> {
            unsafe {
                let mut raw = std::ptr::null_mut();
                (Interface::vtable(self).Arguments)(Interface::as_raw(self), &mut raw).ok()?;
                Ok(std::mem::transmute::<*mut c_void, HSTRING>(raw))
            }
        }
    }

    // `Windows.UI.Notifications.IToastDismissedEventArgs`.
    windows_core::imp::define_interface!(
        IToastDismissedEventArgs,
        IToastDismissedEventArgs_Vtbl,
        0x3f89_d935_d9cb_4538_a0f0_ffe7_6599_38f8
    );
    impl RuntimeType for IToastDismissedEventArgs {
        const SIGNATURE: windows_core::imp::ConstBuffer =
            windows_core::imp::ConstBuffer::for_interface::<Self>();
    }
    #[repr(C)]
    #[allow(non_snake_case)]
    pub struct IToastDismissedEventArgs_Vtbl {
        pub base__: windows_core::IInspectable_Vtbl,
        pub Reason: unsafe extern "system" fn(*mut c_void, *mut ToastDismissalReason) -> HRESULT,
    }

    #[repr(transparent)]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct ToastDismissedEventArgs(IUnknown);
    windows_core::imp::interface_hierarchy!(ToastDismissedEventArgs, IUnknown, IInspectable);
    unsafe impl Interface for ToastDismissedEventArgs {
        type Vtable = IToastDismissedEventArgs_Vtbl;
        const IID: GUID = IToastDismissedEventArgs::IID;
    }
    impl RuntimeName for ToastDismissedEventArgs {
        const NAME: &'static str = "Windows.UI.Notifications.ToastDismissedEventArgs";
    }
    impl RuntimeType for ToastDismissedEventArgs {
        const SIGNATURE: windows_core::imp::ConstBuffer =
            windows_core::imp::ConstBuffer::for_class::<Self, IToastDismissedEventArgs>();
    }
    impl ToastDismissedEventArgs {
        pub fn reason(&self) -> windows_core::Result<ToastDismissalReason> {
            unsafe {
                let mut r = ToastDismissalReason::default();
                (Interface::vtable(self).Reason)(Interface::as_raw(self), &mut r).ok()?;
                Ok(r)
            }
        }
    }

    // `Windows.UI.Notifications.IToastFailedEventArgs`.
    windows_core::imp::define_interface!(
        IToastFailedEventArgs,
        IToastFailedEventArgs_Vtbl,
        0x3517_6862_cfd4_44f8_ad64_f500_fd89_6c3b
    );
    impl RuntimeType for IToastFailedEventArgs {
        const SIGNATURE: windows_core::imp::ConstBuffer =
            windows_core::imp::ConstBuffer::for_interface::<Self>();
    }
    #[repr(C)]
    #[allow(non_snake_case)]
    pub struct IToastFailedEventArgs_Vtbl {
        pub base__: windows_core::IInspectable_Vtbl,
        pub ErrorCode: unsafe extern "system" fn(*mut c_void, *mut HRESULT) -> HRESULT,
    }

    #[repr(transparent)]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct ToastFailedEventArgs(IUnknown);
    windows_core::imp::interface_hierarchy!(ToastFailedEventArgs, IUnknown, IInspectable);
    unsafe impl Interface for ToastFailedEventArgs {
        type Vtable = IToastFailedEventArgs_Vtbl;
        const IID: GUID = IToastFailedEventArgs::IID;
    }
    impl RuntimeName for ToastFailedEventArgs {
        const NAME: &'static str = "Windows.UI.Notifications.ToastFailedEventArgs";
    }
    impl RuntimeType for ToastFailedEventArgs {
        const SIGNATURE: windows_core::imp::ConstBuffer =
            windows_core::imp::ConstBuffer::for_class::<Self, IToastFailedEventArgs>();
    }
    impl ToastFailedEventArgs {
        pub fn error_code(&self) -> windows_core::Result<HRESULT> {
            unsafe {
                let mut hr = HRESULT(0);
                (Interface::vtable(self).ErrorCode)(Interface::as_raw(self), &mut hr).ok()?;
                Ok(hr)
            }
        }
    }

    // `Windows.UI.Notifications.IToastNotification`.
    windows_core::imp::define_interface!(
        IToastNotification,
        IToastNotification_Vtbl,
        0x997e_2675_059e_4e60_8b06_1760_917c_8b80
    );
    impl RuntimeType for IToastNotification {
        const SIGNATURE: windows_core::imp::ConstBuffer =
            windows_core::imp::ConstBuffer::for_interface::<Self>();
    }
    #[repr(C)]
    #[allow(non_snake_case)]
    pub struct IToastNotification_Vtbl {
        pub base__: windows_core::IInspectable_Vtbl,
        pub Content: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
        pub SetExpirationTime: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
        pub ExpirationTime: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
        pub Dismissed: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
        pub RemoveDismissed: unsafe extern "system" fn(*mut c_void, i64) -> HRESULT,
        pub Activated: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
        pub RemoveActivated: unsafe extern "system" fn(*mut c_void, i64) -> HRESULT,
        pub Failed: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
        pub RemoveFailed: unsafe extern "system" fn(*mut c_void, i64) -> HRESULT,
    }

    // `Windows.UI.Notifications.IToastNotificationFactory`.
    windows_core::imp::define_interface!(
        IToastNotificationFactory,
        IToastNotificationFactory_Vtbl,
        0x0412_4b20_82c6_4229_b109_fd9e_d466_2b53
    );
    #[repr(C)]
    #[allow(non_snake_case)]
    pub struct IToastNotificationFactory_Vtbl {
        pub base__: windows_core::IInspectable_Vtbl,
        pub CreateToastNotification:
            unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT,
    }

    #[repr(transparent)]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct ToastNotification(IUnknown);
    windows_core::imp::interface_hierarchy!(ToastNotification, IUnknown, IInspectable);
    unsafe impl Interface for ToastNotification {
        type Vtable = IToastNotification_Vtbl;
        const IID: GUID = IToastNotification::IID;
    }
    impl RuntimeName for ToastNotification {
        const NAME: &'static str = "Windows.UI.Notifications.ToastNotification";
    }
    impl RuntimeType for ToastNotification {
        const SIGNATURE: windows_core::imp::ConstBuffer =
            windows_core::imp::ConstBuffer::for_class::<Self, IToastNotification>();
    }
    // WinRT ToastNotification is agile (free-threaded marshaler), matching windows-rs.
    unsafe impl Send for ToastNotification {}
    unsafe impl Sync for ToastNotification {}

    impl ToastNotification {
        pub fn create(doc: &XmlDocument) -> windows_core::Result<Self> {
            let factory: IToastNotificationFactory =
                windows_core::factory::<Self, IToastNotificationFactory>()?;
            unsafe {
                let mut raw = std::ptr::null_mut();
                (Interface::vtable(&factory).CreateToastNotification)(
                    Interface::as_raw(&factory),
                    Interface::as_raw(doc),
                    &mut raw,
                )
                .ok()?;
                windows_core::Type::from_abi(raw)
            }
        }

        pub fn activated(
            &self,
            handler: &TypedEventHandler<ToastNotification, IInspectable>,
        ) -> windows_core::Result<i64> {
            unsafe {
                let mut token = 0i64;
                (Interface::vtable(self).Activated)(
                    Interface::as_raw(self),
                    Interface::as_raw(handler),
                    &mut token,
                )
                .ok()?;
                Ok(token)
            }
        }

        pub fn remove_activated(&self, token: i64) -> windows_core::Result<()> {
            unsafe {
                (Interface::vtable(self).RemoveActivated)(Interface::as_raw(self), token).ok()
            }
        }

        pub fn dismissed(
            &self,
            handler: &TypedEventHandler<ToastNotification, ToastDismissedEventArgs>,
        ) -> windows_core::Result<i64> {
            unsafe {
                let mut token = 0i64;
                (Interface::vtable(self).Dismissed)(
                    Interface::as_raw(self),
                    Interface::as_raw(handler),
                    &mut token,
                )
                .ok()?;
                Ok(token)
            }
        }

        pub fn remove_dismissed(&self, token: i64) -> windows_core::Result<()> {
            unsafe {
                (Interface::vtable(self).RemoveDismissed)(Interface::as_raw(self), token).ok()
            }
        }

        pub fn failed(
            &self,
            handler: &TypedEventHandler<ToastNotification, ToastFailedEventArgs>,
        ) -> windows_core::Result<i64> {
            unsafe {
                let mut token = 0i64;
                (Interface::vtable(self).Failed)(
                    Interface::as_raw(self),
                    Interface::as_raw(handler),
                    &mut token,
                )
                .ok()?;
                Ok(token)
            }
        }

        pub fn remove_failed(&self, token: i64) -> windows_core::Result<()> {
            unsafe { (Interface::vtable(self).RemoveFailed)(Interface::as_raw(self), token).ok() }
        }
    }

    // `Windows.UI.Notifications.IToastNotifier`.
    windows_core::imp::define_interface!(
        IToastNotifier,
        IToastNotifier_Vtbl,
        0x7592_7b93_03f3_41ec_91d3_6e5b_ac1b_38e7
    );
    #[repr(C)]
    #[allow(non_snake_case)]
    pub struct IToastNotifier_Vtbl {
        pub base__: windows_core::IInspectable_Vtbl,
        pub Show: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
        pub Hide: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
        pub Setting: unsafe extern "system" fn(*mut c_void, *mut NotificationSetting) -> HRESULT,
        pub AddToSchedule: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
        pub RemoveFromSchedule: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
        pub GetScheduledToastNotifications:
            unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    }

    #[repr(transparent)]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct ToastNotifier(IUnknown);
    windows_core::imp::interface_hierarchy!(ToastNotifier, IUnknown, IInspectable);
    unsafe impl Interface for ToastNotifier {
        type Vtable = IToastNotifier_Vtbl;
        const IID: GUID = IToastNotifier::IID;
    }

    impl ToastNotifier {
        pub fn show(&self, toast: &ToastNotification) -> windows_core::Result<()> {
            unsafe {
                (Interface::vtable(self).Show)(Interface::as_raw(self), Interface::as_raw(toast))
                    .ok()
            }
        }

        pub fn setting(&self) -> windows_core::Result<NotificationSetting> {
            unsafe {
                let mut setting = NotificationSetting::default();
                (Interface::vtable(self).Setting)(Interface::as_raw(self), &mut setting).ok()?;
                Ok(setting)
            }
        }
    }

    // `Windows.UI.Notifications.IToastNotificationManagerStatics`.
    windows_core::imp::define_interface!(
        IToastNotificationManagerStatics,
        IToastNotificationManagerStatics_Vtbl,
        0x50ac_103f_d235_4598_bbef_98fe_4d1a_3ad4
    );
    #[repr(C)]
    #[allow(non_snake_case)]
    pub struct IToastNotificationManagerStatics_Vtbl {
        pub base__: windows_core::IInspectable_Vtbl,
        pub CreateToastNotifier:
            unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
        pub CreateToastNotifierWithId:
            unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT,
        pub GetTemplateContent:
            unsafe extern "system" fn(*mut c_void, i32, *mut *mut c_void) -> HRESULT,
    }

    pub struct ToastNotificationManager;
    impl RuntimeName for ToastNotificationManager {
        const NAME: &'static str = "Windows.UI.Notifications.ToastNotificationManager";
    }

    impl ToastNotificationManager {
        pub fn create_toast_notifier_with_id(app_id: &str) -> windows_core::Result<ToastNotifier> {
            let statics: IToastNotificationManagerStatics =
                windows_core::factory::<Self, IToastNotificationManagerStatics>()?;
            let wide = HSTRING::from(app_id);
            unsafe {
                let mut raw = std::ptr::null_mut();
                (Interface::vtable(&statics).CreateToastNotifierWithId)(
                    Interface::as_raw(&statics),
                    std::mem::transmute_copy(&wide),
                    &mut raw,
                )
                .ok()?;
                windows_core::Type::from_abi(raw)
            }
        }
    }

    /// Win32 `NOTIFICATION_USER_INPUT_DATA` for `INotificationActivationCallback`.
    #[repr(C)]
    pub struct NotificationUserInputData {
        pub key: PCWSTR,
        pub value: PCWSTR,
    }

    /// Win32 `INotificationActivationCallback` (`53e31837-6600-4a81-9395-75cffe746f94`).
    #[interface("53e31837-6600-4a81-9395-75cffe746f94")]
    pub unsafe trait INotificationActivationCallback: IUnknown {
        pub fn Activate(
            &self,
            app_user_model_id: PCWSTR,
            invoked_args: PCWSTR,
            data: *const NotificationUserInputData,
            count: u32,
        ) -> HRESULT;
    }
}

use winrt::{
    INotificationActivationCallback, INotificationActivationCallback_Impl,
    IToastActivatedEventArgs, NotificationSetting, NotificationUserInputData,
    ToastDismissalReason, ToastDismissedEventArgs, ToastFailedEventArgs, ToastNotification,
    ToastNotificationManager, XmlDocument,
};

#[implement(INotificationActivationCallback)]
struct ToastActivator;

impl INotificationActivationCallback_Impl for ToastActivator_Impl {
    unsafe fn Activate(
        &self,
        _app_user_model_id: PCWSTR,
        invoked_args: PCWSTR,
        _data: *const NotificationUserInputData,
        _count: u32,
    ) -> HRESULT {
        let arg = if invoked_args.is_null() {
            String::new()
        } else {
            unsafe { invoked_args.to_string().unwrap_or_default() }
        };
        handle_toast_activation(&arg, None);
        HRESULT(0)
    }
}

#[implement(IClassFactory)]
struct ToastActivatorFactory;

impl IClassFactory_Impl for ToastActivatorFactory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<'_, IUnknown>,
        iid: *const GUID,
        object: *mut *mut c_void,
    ) -> windows_core::Result<()> {
        if object.is_null() {
            return Err(windows_core::Error::from(E_POINTER));
        }
        unsafe {
            *object = std::ptr::null_mut();
        }
        if outer.is_some() {
            return Err(windows_core::Error::from(CLASS_E_NOAGGREGATION));
        }
        if iid.is_null() {
            return Err(windows_core::Error::from(E_POINTER));
        }
        let activator: INotificationActivationCallback = ToastActivator.into();
        unsafe { activator.query(iid, object).ok() }
    }

    fn LockServer(&self, _flock: BOOL) -> windows_core::Result<()> {
        Ok(())
    }
}

type ClickCallback = Arc<dyn Fn(Option<Target>) + Send + Sync>;

struct NotifyState {
    store: ClickStore<ToastNotification>,
    com_cookie: Option<u32>,
    aumid_registered: bool,
}

static STATE: std::sync::LazyLock<Mutex<NotifyState>> = std::sync::LazyLock::new(|| {
    Mutex::new(NotifyState {
        store: ClickStore::new(generate_run_nonce()),
        com_cookie: None,
        aumid_registered: false,
    })
});

static ON_CLICK: Mutex<Option<ClickCallback>> = Mutex::new(None);
static PROCESS_AUMID_ONCE: Once = Once::new();

fn invoke_click(target: Option<Target>) {
    let cb = ON_CLICK.lock().unwrap().clone();
    if let Some(cb) = cb {
        cb(target);
    }
}

fn handle_toast_activation(arg: &str, known_id: Option<u64>) {
    let (action, dropped_handle) = {
        let mut guard = STATE.lock().unwrap();
        guard.store.activate_toast(arg, known_id)
    };
    drop(dropped_handle);
    match action {
        ActivationAction::Route(target) => invoke_click(target),
        ActivationAction::RestoreOnly => invoke_click(None),
        ActivationAction::Ignore => {}
    }
}

/// Bind this process to `Noise.Desktop` early at startup (before creating the
/// main window) so taskbar grouping and Windows notifications share one AUMID.
pub fn init_process_identity() {
    PROCESS_AUMID_ONCE.call_once(|| {
        // SAFETY: static null-terminated UTF-16 AUMID string.
        if let Err(e) = unsafe { SetCurrentProcessExplicitAppUserModelID(AUMID_WIDE) } {
            super::log::line("notify", &format!("SetCurrentProcessExplicitAppUserModelID failed: {e}"));
        }
    });
}

fn ensure_brand_icon_file() -> Option<PathBuf> {
    let dir = super::config::app_data_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return None;
    }
    let path = dir.join("notify-icon.png");
    let png = super::icon::brand_png_bytes();
    let needs_write = match std::fs::read(&path) {
        Ok(existing) => existing != png,
        Err(_) => true,
    };
    if needs_write
        && let Err(e) = std::fs::write(&path, png)
    {
        super::log::line("notify", &format!("could not write notification icon: {e}"));
        return None;
    }
    Some(path)
}

fn set_reg_sz(hkey: HKEY, name: Option<&str>, value: &str) -> bool {
    let name_wide: Option<Vec<u16>> =
        name.map(|s| s.encode_utf16().chain(std::iter::once(0)).collect());
    let val_wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = unsafe {
        std::slice::from_raw_parts(val_wide.as_ptr() as *const u8, val_wide.len() * 2)
    };
    let name_ptr = name_wide
        .as_ref()
        .map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr()));
    unsafe { RegSetValueExW(hkey, name_ptr, Some(0), REG_SZ, Some(bytes)).is_ok() }
}

fn set_reg_dword(hkey: HKEY, name: &str, value: u32) -> bool {
    let name_wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = value.to_le_bytes();
    unsafe {
        RegSetValueExW(
            hkey,
            PCWSTR(name_wide.as_ptr()),
            Some(0),
            REG_DWORD,
            Some(&bytes),
        )
        .is_ok()
    }
}

fn create_hkcu_subkey(subkey: &str) -> Option<HKEY> {
    let wide: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(wide.as_ptr()),
            Some(0),
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
    };
    if status.is_ok() { Some(hkey) } else { None }
}

/// Register per-user AUMID metadata and COM LocalServer32 so WinRT toasts work
/// for both MSI-installed and portable builds with Noise branding and Action
/// Center click routing.
fn register_aumid_and_com_server() -> bool {
    let aumid_key = format!("Software\\Classes\\AppUserModelId\\{AUMID}");
    let Some(hkey) = create_hkcu_subkey(&aumid_key) else {
        super::log::line("notify", "could not open HKCU AppUserModelId registry key");
        return false;
    };
    let mut ok = set_reg_sz(hkey, Some("DisplayName"), "Noise");
    if let Some(icon_path) = ensure_brand_icon_file()
        && let Some(icon_str) = icon_path.to_str()
    {
        ok &= set_reg_sz(hkey, Some("IconUri"), icon_str);
    }
    let _ = set_reg_sz(hkey, Some("IconBackgroundColor"), "0");
    let _ = set_reg_dword(hkey, "ShowInSettings", 1);
    let _ = set_reg_sz(hkey, Some("CustomActivator"), ACTIVATOR_CLSID_STR);
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    if let Ok(exe) = std::env::current_exe()
        && let Some(cmd) = format_local_server_command(&exe)
    {
        let clsid_key = format!("Software\\Classes\\CLSID\\{ACTIVATOR_CLSID_STR}\\LocalServer32");
        if let Some(clsid_hkey) = create_hkcu_subkey(&clsid_key) {
            if !set_reg_sz(clsid_hkey, None, &cmd) {
                super::log::line("notify", "could not write toast COM LocalServer32 value");
            }
            unsafe {
                let _ = RegCloseKey(clsid_hkey);
            }
        }
    }
    ok
}

pub fn create_icon(
    icon: tray_icon::Icon,
    menu: tray_icon::menu::Menu,
) -> tray_icon::Result<tray_icon::TrayIcon> {
    // In tray-icon 0.27 the builder allocates a generated string ID from
    // the same counter as the Win32 uID. Supply our own string ID so the
    // first and only native icon really gets TRAY_UID.
    tray_icon::TrayIcon::with_id(
        "noise",
        tray_icon::TrayIconAttributes {
            menu: Some(Box::new(menu)),
            tooltip: Some("Noise".into()),
            icon: Some(icon),
            ..Default::default()
        },
    )
}

/// Initialize native notification click handling:
/// - sets the process AUMID and registers per-user AUMID + COM activator;
/// - registers the in-process COM `INotificationActivationCallback` server;
/// - subclasses the tray icon window (if present) for legacy balloon clicks.
pub fn install(tray_hwnd: Option<isize>, on_click: impl Fn(Option<Target>) + Send + Sync + 'static) {
    init_process_identity();
    *ON_CLICK.lock().unwrap() = Some(Arc::new(on_click));

    let aumid_ok = register_aumid_and_com_server();
    let factory: IClassFactory = ToastActivatorFactory.into();
    let cookie = unsafe {
        CoRegisterClassObject(
            &ACTIVATOR_CLSID,
            &factory,
            CLSCTX_LOCAL_SERVER,
            REGCLS_MULTIPLEUSE,
        )
    };
    let com_cookie = match cookie {
        Ok(c) => Some(c),
        Err(e) => {
            super::log::line("notify", &format!("CoRegisterClassObject failed: {e}"));
            None
        }
    };
    {
        let mut guard = STATE.lock().unwrap();
        if let Some(old_cookie) = guard.com_cookie.replace_if_some(com_cookie) {
            unsafe {
                let _ = CoRevokeClassObject(old_cookie);
            }
        }
        guard.aumid_registered = aumid_ok;
    }

    if let Some(hwnd) = tray_hwnd {
        unsafe extern "system" fn proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
            _id: usize,
            _data: usize,
        ) -> LRESULT {
            if msg == WM_USER_TRAYICON && (lparam.0 as u32 & 0xffff) == NIN_BALLOONUSERCLICK {
                let target = STATE.lock().unwrap().store.take_balloon_target();
                invoke_click(target);
            }
            // SAFETY: the default handling for a subclassed window.
            unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
        }
        // SAFETY: the tray window lives as long as the tray icon, which lives as
        // long as the event loop; the subclass procedure is a plain function.
        let installed = unsafe {
            SetWindowSubclass(HWND(hwnd as *mut _), Some(proc), SUBCLASS_ID, 0).as_bool()
        };
        if !installed {
            super::log::line("notify", "SetWindowSubclass on tray window failed");
        }
    }
}

trait OptionReplaceExt<T> {
    fn replace_if_some(&mut self, next: Option<T>) -> Option<T>;
}

impl<T> OptionReplaceExt<T> for Option<T> {
    fn replace_if_some(&mut self, next: Option<T>) -> Option<T> {
        match next {
            Some(v) => self.replace(v),
            None => None,
        }
    }
}

/// Revoke the in-process COM class object and drop retained WinRT handles on exit.
pub fn shutdown() {
    let (cookie, handles) = {
        let mut guard = STATE.lock().unwrap();
        (guard.com_cookie.take(), guard.store.clear_handles())
    };
    drop(handles);
    if let Some(cookie) = cookie {
        unsafe {
            let _ = CoRevokeClassObject(cookie);
        }
    }
}

/// Copy `text` into a fixed UTF-16 field, cut to fit with its terminator.
fn fill(field: &mut [u16], text: &str) {
    let clean: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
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

/// Post a Win32 tray balloon notification (`Shell_NotifyIconW`). Clears any
/// active balloon first when `body` is non-empty so repeated messages with
/// identical text are not silently dropped by Explorer.
fn show_balloon(
    tray_hwnd: isize,
    title: &str,
    body: &str,
    silent: bool,
    target: Option<Target>,
) -> Delivery {
    let hwnd = HWND(tray_hwnd as *mut _);
    if !body.is_empty() {
        let clear = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_UID,
            uFlags: NIF_INFO,
            ..Default::default()
        };
        // SAFETY: clearing an active balloon on our own tray icon before
        // posting a fresh one prevents Windows from coalescing/dropping it.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &clear);
        }
    }
    let mut flags = NIIF_INFO | NIIF_RESPECT_QUIET_TIME;
    if silent {
        flags |= NIIF_NOSOUND;
    }
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        uFlags: NIF_INFO,
        dwInfoFlags: flags,
        ..Default::default()
    };
    fill(&mut data.szInfoTitle, title);
    fill(&mut data.szInfo, body);
    // SAFETY: a size-initialised NOTIFYICONDATAW for our own icon.
    let ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data).as_bool() };
    if ok {
        STATE.lock().unwrap().store.set_balloon_target(target);
        Delivery::Balloon
    } else {
        super::log::line(
            "notify",
            &format!(
                "Shell_NotifyIconW(NIM_MODIFY, NIF_INFO) failed: {}",
                std::io::Error::last_os_error()
            ),
        );
        Delivery::Failed
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingDecision {
    Show,
    Suppress,
    Fallback,
}

fn classify_notifier_setting(setting: NotificationSetting) -> SettingDecision {
    match setting {
        NotificationSetting::ENABLED => SettingDecision::Show,
        NotificationSetting::DISABLED_FOR_APPLICATION
        | NotificationSetting::DISABLED_FOR_USER
        | NotificationSetting::DISABLED_BY_GROUP_POLICY => SettingDecision::Suppress,
        _ => SettingDecision::Fallback,
    }
}

/// Post a WinRT `ToastNotification` with per-notification click routing.
/// Returns `Ok(Delivery::Toast | Delivery::SuppressedByOs)` or `Err(reason)`
/// when the caller should fall back to `Shell_NotifyIconW`.
fn try_show_winrt_toast(
    tray_hwnd: Option<isize>,
    req: &Request<'_>,
) -> Result<Delivery, String> {
    let notifier = ToastNotificationManager::create_toast_notifier_with_id(AUMID)
        .map_err(|e| format!("CreateToastNotifierWithId failed: {e}"))?;

    match notifier.setting().map(classify_notifier_setting) {
        Ok(SettingDecision::Show) => {}
        Ok(SettingDecision::Suppress) => return Ok(Delivery::SuppressedByOs),
        Ok(SettingDecision::Fallback) => {
            return Err("ToastNotifier unavailable for manifest/app registration".into());
        }
        Err(e) => return Err(format!("ToastNotifier::Setting failed: {e}")),
    }

    let (id, launch, evicted) = STATE.lock().unwrap().store.allocate_toast(req.target.clone());
    drop(evicted);

    let xml = build_toast_xml(req.title, req.body, &launch, req.silent);
    let doc = match XmlDocument::from_xml(&xml) {
        Ok(doc) => doc,
        Err(e) => {
            let dropped = STATE.lock().unwrap().store.remove_toast(id);
            drop(dropped);
            return Err(format!("XmlDocument::LoadXml failed: {e}"));
        }
    };
    let toast = match ToastNotification::create(&doc) {
        Ok(toast) => toast,
        Err(e) => {
            let dropped = STATE.lock().unwrap().store.remove_toast(id);
            drop(dropped);
            return Err(format!("CreateToastNotification failed: {e}"));
        }
    };

    let activated_handler =
        TypedEventHandler::<ToastNotification, IInspectable>::new(move |_sender, args| {
            let arg = args
                .as_ref()
                .and_then(|insp| insp.cast::<IToastActivatedEventArgs>().ok())
                .and_then(|a| a.arguments().ok())
                .map(|s| s.to_string_lossy())
                .unwrap_or_default();
            handle_toast_activation(&arg, Some(id));
            Ok(())
        });
    if let Err(e) = toast.activated(&activated_handler) {
        super::log::line("notify", &format!("ToastNotification::Activated attach failed: {e}"));
    }

    let dismissed_handler =
        TypedEventHandler::<ToastNotification, ToastDismissedEventArgs>::new(move |_sender, args| {
            let timed_out = args
                .as_ref()
                .and_then(|a| a.reason().ok())
                .is_some_and(|r| r == ToastDismissalReason::TIMED_OUT);
            let dropped = STATE.lock().unwrap().store.dismiss_toast(id, timed_out);
            drop(dropped);
            Ok(())
        });
    let _ = toast.dismissed(&dismissed_handler);

    let fb_title = req.title.to_owned();
    let fb_body = req.body.to_owned();
    let fb_silent = req.silent;
    let failed_handler =
        TypedEventHandler::<ToastNotification, ToastFailedEventArgs>::new(move |_sender, args| {
            let hr = args
                .as_ref()
                .and_then(|a| a.error_code().ok())
                .unwrap_or(HRESULT(0));
            super::log::line(
                "notify",
                &format!("WinRT toast failed asynchronously: 0x{:08x}", hr.0 as u32),
            );
            let removed = STATE.lock().unwrap().store.remove_toast(id);
            if let Some((target, handle)) = removed {
                drop(handle);
                if let Some(hwnd) = tray_hwnd {
                    let _ = show_balloon(hwnd, &fb_title, &fb_body, fb_silent, target);
                }
            }
            Ok(())
        });
    let _ = toast.failed(&failed_handler);

    // Retain the ToastNotification before Show() so even immediate callbacks
    // see it and Action Center clicks keep the event source alive.
    let replaced = STATE.lock().unwrap().store.attach_handle(id, toast.clone());
    drop(replaced);

    if let Err(e) = notifier.show(&toast) {
        let dropped = STATE.lock().unwrap().store.remove_toast(id);
        drop(dropped);
        return Err(format!("ToastNotifier::Show failed: {e}"));
    }

    Ok(Delivery::Toast)
}

/// Show a Noise-branded Windows notification. Prefers WinRT `ToastNotification`
/// (with per-notification click routing and Focus Assist / quiet-time support)
/// and falls back to the tray balloon when WinRT is unavailable or fails.
pub fn show(tray_hwnd: Option<isize>, req: &Request<'_>) -> Delivery {
    let aumid_ready = STATE.lock().unwrap().aumid_registered;
    if aumid_ready {
        match try_show_winrt_toast(tray_hwnd, req) {
            Ok(delivery) => return delivery,
            Err(reason) => {
                super::log::line("notify", &format!("{reason}; falling back to tray balloon"));
            }
        }
    }
    match tray_hwnd {
        Some(hwnd) => show_balloon(hwnd, req.title, req.body, req.silent, req.target.clone()),
        None => Delivery::Failed,
    }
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
        assert_eq!(
            show_balloon(tray.window_handle() as isize, "", "", false, None),
            Delivery::Balloon
        );
    }

    #[test]
    fn tray_icon_constants_match_crate_contract() {
        assert_eq!(TRAY_UID, 1);
        assert_eq!(WM_USER_TRAYICON, 6002);
        assert_eq!(NIN_BALLOONUSERCLICK, 0x0405);
    }

    #[test]
    fn notification_text_is_cut_to_fit() {
        let mut field = [1u16; 8];
        fill(&mut field, "Noise\n#general and more");
        assert_eq!(String::from_utf16_lossy(&field[..7]), "Noise #");
        assert_eq!(field[7], 0);
        let mut field = [1u16; 4];
        fill(&mut field, "ab😀");
        assert_eq!(
            &field[..3],
            &[b'a' as u16, b'b' as u16, 0],
            "no half surrogate"
        );
    }

    #[test]
    fn launch_arg_round_trips_opaque_ids_without_private_data() {
        let arg = format_launch_arg(0x0123_4567_89ab_cdef, 42);
        assert_eq!(arg, "noise:v1:p=0123456789abcdef:id=42");
        assert_eq!(parse_launch_arg(&arg), Some((0x0123_4567_89ab_cdef, 42)));
        assert_eq!(parse_launch_arg(""), None);
        assert_eq!(parse_launch_arg("noise:v1:p=xyz:id=1"), None);
        assert_eq!(parse_launch_arg("noise:v1:p=1:id="), None);
        assert_eq!(parse_launch_arg("noise:v2:p=1:id=1"), None);
        assert_eq!(parse_launch_arg("https://secret.example/dm/5"), None);
    }

    #[test]
    fn toast_xml_escapes_untrusted_text_and_controls_sound_without_stealing_focus() {
        let launch = format_launch_arg(0xfeed, 7);
        let normal = build_toast_xml("Srv & <Test>", "New message from \"Alice\"\n\0<img/>", &launch, false);
        assert!(normal.contains(r#"launch="noise:v1:p=000000000000feed:id=7""#));
        assert!(normal.contains("<text>Srv &amp; &lt;Test&gt;</text>"));
        assert!(normal.contains("<text>New message from &quot;Alice&quot; &lt;img/&gt;</text>"));
        assert!(!normal.contains("<audio"), "normal notifications use OS sound");
        assert!(!normal.contains("scenario="), "must not steal focus");
        assert!(!normal.contains("secret.example"));

        let silent = build_toast_xml("Noise", "Alice invites you to Lounge", &launch, true);
        assert!(silent.contains(r#"<audio silent="true"/>"#));
    }

    #[test]
    fn update_review_is_routed_once_and_only_in_the_current_run() {
        let mut store = ClickStore::<u32>::new(0xabcd);
        let target = Target::ReviewUpdate { version: "3.0.0".into() };
        let (id, arg, _) = store.allocate_toast(Some(target.clone()));
        let mut restarted = ClickStore::<u32>::new(0xdcba);
        assert_eq!(restarted.activate_toast(&arg, None), (ActivationAction::RestoreOnly, None));
        assert_eq!(store.activate_toast(&arg, Some(id)), (ActivationAction::Route(Some(target.clone())), None));
        assert_eq!(store.activate_toast(&arg, None), (ActivationAction::Ignore, None));
        store.set_balloon_target(Some(target.clone()));
        assert_eq!(store.take_balloon_target(), Some(target));
        assert_eq!(store.take_balloon_target(), None);
    }

    #[test]
    fn click_store_routes_each_notification_independently_and_deduplicates() {
        let mut store = ClickStore::<u32>::new(0xabcd);
        let t1 = Target::Channel {
            origin: "https://alpha.example".into(),
            channel: Some(10),
        };
        let t2 = Target::Channel {
            origin: "https://beta.example".into(),
            channel: Some(20),
        };
        let t3 = Target::Channel {
            origin: "https://alpha.example".into(),
            channel: Some(30),
        };

        let (id1, arg1, _) = store.allocate_toast(Some(t1.clone()));
        store.attach_handle(id1, 101);
        let (id2, arg2, _) = store.allocate_toast(Some(t2.clone()));
        store.attach_handle(id2, 102);
        // Tray notice (None target) must NOT overwrite or clear earlier targets.
        let (id_notice, arg_notice, _) = store.allocate_toast(None);
        store.attach_handle(id_notice, 103);
        let (id3, arg3, _) = store.allocate_toast(Some(t3.clone()));
        store.attach_handle(id3, 104);

        // Banner timing out into Action Center keeps its target and handle.
        assert_eq!(store.dismiss_toast(id1, true), None);

        // Click out of order: #2 first, then #1 (from Action Center), then tray notice, then #3.
        assert_eq!(
            store.activate_toast(&arg2, Some(id2)),
            (ActivationAction::Route(Some(t2.clone())), Some(102))
        );
        // Duplicate COM callback for #2 is ignored cleanly.
        assert_eq!(
            store.activate_toast(&arg2, None),
            (ActivationAction::Ignore, None)
        );
        // #1 still routes to alpha.example channel 10!
        assert_eq!(
            store.activate_toast(&arg1, None),
            (ActivationAction::Route(Some(t1)), Some(101))
        );
        // Tray notice restores window without switching channels.
        assert_eq!(
            store.activate_toast(&arg_notice, Some(id_notice)),
            (ActivationAction::Route(None), Some(103))
        );
        // User dismissing #3 removes it so a later stale callback cannot route it.
        assert_eq!(store.dismiss_toast(id3, false), Some(104));
        assert_eq!(
            store.activate_toast(&arg3, Some(id3)),
            (ActivationAction::Ignore, None)
        );

        // Stale launch arg from a previous Noise process restores window only.
        let stale = format_launch_arg(0x1111, 1);
        assert_eq!(
            store.activate_toast(&stale, None),
            (ActivationAction::RestoreOnly, None)
        );
    }

    #[test]
    fn click_store_evicts_oldest_past_bound_and_isolates_balloon_target() {
        let mut store = ClickStore::<u64>::new(0x42);
        let mut first_arg = String::new();
        for i in 0..(MAX_ACTIVE_TOASTS + 5) {
            let (id, arg, evicted) = store.allocate_toast(Some(Target::Channel {
                origin: format!("https://s{i}.example"),
                channel: Some(i as u64),
            }));
            store.attach_handle(id, id);
            if i == 0 {
                first_arg = arg;
            }
            if i < MAX_ACTIVE_TOASTS {
                assert!(evicted.is_empty());
            } else {
                assert_eq!(evicted.len(), 1);
            }
        }
        assert_eq!(store.toasts.len(), MAX_ACTIVE_TOASTS);
        assert_eq!(
            store.activate_toast(&first_arg, None),
            (ActivationAction::Ignore, None)
        );

        // Balloon fallback target does not disturb WinRT toast targets.
        let bt = Target::Channel {
            origin: "https://balloon.example".into(),
            channel: Some(99),
        };
        store.set_balloon_target(Some(bt.clone()));
        assert_eq!(store.take_balloon_target(), Some(bt));
        assert_eq!(store.take_balloon_target(), None);
        assert_eq!(store.toasts.len(), MAX_ACTIVE_TOASTS);
    }

    #[test]
    fn local_server_command_quotes_and_rejects_unsafe_paths() {
        assert_eq!(
            format_local_server_command(Path::new(r"C:\Program Files\Noise\Noise.exe")).as_deref(),
            Some(r#""C:\Program Files\Noise\Noise.exe" --toast-activated"#)
        );
        assert_eq!(
            format_local_server_command(Path::new("C:\\bad\"path\\Noise.exe")),
            None
        );
        assert_eq!(format_local_server_command(Path::new("")), None);
    }

    #[test]
    fn registration_belongs_only_to_the_executable_it_names() {
        let installed = Path::new(r"C:\Users\a\AppData\Local\Programs\Noise\Noise.exe");
        let portable = Path::new(r"D:\Tools\Noise\Noise.exe");
        let command = format_local_server_command(installed).unwrap();
        assert!(registration_owned_by(&command, installed));
        // Uninstalling the MSI keeps a portable copy's registration.
        assert!(!registration_owned_by(&command, portable));
        assert!(!registration_owned_by(
            &format_local_server_command(portable).unwrap(),
            installed
        ));
        // Windows paths ignore case and separator style.
        assert!(registration_owned_by(
            r#""c:/users/a/appdata/local/programs/noise/NOISE.EXE" --toast-activated"#,
            installed
        ));
        assert!(registration_owned_by(
            r#""\\?\C:\Users\a\AppData\Local\Programs\Noise\Noise.exe" --toast-activated"#,
            installed
        ));
        // A prefix of the path, or an unquoted or empty command, is not ours.
        assert!(!registration_owned_by(
            r#""C:\Users\a\AppData\Local\Programs\Noise\Noise.exe.old" x"#,
            installed
        ));
        assert!(!registration_owned_by(
            r"C:\Users\a\AppData\Local\Programs\Noise\Noise.exe",
            installed
        ));
        assert!(!registration_owned_by(r#""" --toast-activated"#, installed));
        assert!(!registration_owned_by("", installed));
    }

    #[test]
    fn process_and_installer_shortcut_use_one_app_user_model_id() {
        // SAFETY: a static null-terminated UTF-16 string.
        assert_eq!(unsafe { AUMID_WIDE.to_string() }.unwrap(), AUMID);
        let wxs = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("desktop/Noise.wxs"),
        )
        .expect("read the Windows installer definition");
        assert!(wxs.contains(&format!(
            r#"<ShortcutProperty Key="System.AppUserModel.ID" Value="{AUMID}" />"#
        )));
        assert!(wxs.contains(&format!(
            r#"<ShortcutProperty Key="System.AppUserModel.ToastActivatorCLSID" Value="{ACTIVATOR_CLSID_STR}" />"#
        )));
        // The uninstall cleanup runs the installed client with the flag this
        // module handles, never during an upgrade (the next start registers
        // the same path again) and never as a failure of the uninstall.
        assert!(wxs.contains(&format!(r#"ExeCommand="{UNREGISTER_ARG}""#)));
        assert!(wxs.contains(r#"Condition="REMOVE=&quot;ALL&quot; AND NOT UPGRADINGPRODUCTCODE""#));
        assert!(wxs.contains(r#"Return="ignore""#));
    }

    #[test]
    fn com_activator_factory_creates_callback_and_routes_click() {
        // Test our in-process COM IClassFactory + INotificationActivationCallback
        // implementation without writing to HKCU or posting any real notification.
        let received = Arc::new(Mutex::new(Vec::<Option<Target>>::new()));
        let recv_clone = Arc::clone(&received);
        *ON_CLICK.lock().unwrap() = Some(Arc::new(move |t| {
            recv_clone.lock().unwrap().push(t);
        }));

        let target = Target::Channel {
            origin: "https://invite.example".into(),
            channel: Some(77),
        };
        let (id, launch, _) = STATE.lock().unwrap().store.allocate_toast(Some(target.clone()));

        let factory: IClassFactory = ToastActivatorFactory.into();
        let callback: INotificationActivationCallback =
            unsafe { factory.CreateInstance(None) }.expect("CreateInstance");

        let aumid_w: Vec<u16> = AUMID.encode_utf16().chain(std::iter::once(0)).collect();
        let launch_w: Vec<u16> = launch.encode_utf16().chain(std::iter::once(0)).collect();
        let hr = unsafe {
            callback.Activate(
                PCWSTR(aumid_w.as_ptr()),
                PCWSTR(launch_w.as_ptr()),
                std::ptr::null(),
                0,
            )
        };
        assert_eq!(hr, HRESULT(0));

        // Second Activate with same launch arg is deduplicated.
        let hr2 = unsafe {
            callback.Activate(
                PCWSTR(aumid_w.as_ptr()),
                PCWSTR(launch_w.as_ptr()),
                std::ptr::null(),
                0,
            )
        };
        assert_eq!(hr2, HRESULT(0));

        // Clean up global callback before asserting.
        *ON_CLICK.lock().unwrap() = None;
        let _ = STATE.lock().unwrap().store.remove_toast(id);

        assert_eq!(*received.lock().unwrap(), vec![Some(target)]);
    }

    #[test]
    fn notifier_setting_preserves_user_and_policy_opt_outs() {
        assert_eq!(
            classify_notifier_setting(NotificationSetting::ENABLED),
            SettingDecision::Show
        );
        assert_eq!(
            classify_notifier_setting(NotificationSetting::DISABLED_FOR_APPLICATION),
            SettingDecision::Suppress
        );
        assert_eq!(
            classify_notifier_setting(NotificationSetting::DISABLED_FOR_USER),
            SettingDecision::Suppress
        );
        assert_eq!(
            classify_notifier_setting(NotificationSetting::DISABLED_BY_GROUP_POLICY),
            SettingDecision::Suppress
        );
        assert_eq!(
            classify_notifier_setting(NotificationSetting::DISABLED_BY_MANIFEST),
            SettingDecision::Fallback
        );
    }

    #[test]
    fn winrt_toast_xml_and_event_handler_abi_are_accepted_by_windows() {
        // Synthetic WinRT ABI verification: loads XML, builds a ToastNotification,
        // and attaches/detaches Activated, Dismissed, and Failed TypedEventHandlers
        // against the real Windows WinRT runtime WITHOUT calling Show() or writing
        // to the registry or displaying anything to the user's desktop.
        for silent in [false, true] {
            let launch = format_launch_arg(0x1234, 9);
            let xml = build_toast_xml(
                "Noise & Friends",
                "Alice invites you to <Voice #1>",
                &launch,
                silent,
            );
            let doc = XmlDocument::from_xml(&xml).expect("WinRT XmlDocument::LoadXml");
            let toast =
                ToastNotification::create(&doc).expect("WinRT CreateToastNotification");

            let act = TypedEventHandler::<ToastNotification, IInspectable>::new(|_, _| Ok(()));
            let dis =
                TypedEventHandler::<ToastNotification, ToastDismissedEventArgs>::new(|_, _| Ok(()));
            let fail =
                TypedEventHandler::<ToastNotification, ToastFailedEventArgs>::new(|_, _| Ok(()));

            let t_act = toast.activated(&act).expect("attach Activated");
            let t_dis = toast.dismissed(&dis).expect("attach Dismissed");
            let t_fail = toast.failed(&fail).expect("attach Failed");

            toast.remove_activated(t_act).expect("detach Activated");
            toast.remove_dismissed(t_dis).expect("detach Dismissed");
            toast.remove_failed(t_fail).expect("detach Failed");
        }
    }
}
