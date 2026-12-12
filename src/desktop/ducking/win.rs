//! Thin Windows Core Audio (WASAPI) adapter for native audio ducking.
//!
//! All COM interfaces live on a single dedicated MTA worker thread so COM
//! callbacks never block the WebView2 UI thread and never re-enter WASAPI
//! synchronously.

use std::{
    collections::HashMap,
    fs,
    io::Write,
    mem::size_of,
    path::PathBuf,
    sync::mpsc,
};

use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, PROPERTYKEY, S_FALSE, S_OK},
        Media::Audio::{
            AudioSessionDisconnectReason, AudioSessionState, AudioSessionStateExpired,
            DEVICE_STATE, DEVICE_STATE_ACTIVE, EDataFlow, ERole, IAudioSessionControl,
            IAudioSessionControl2, IAudioSessionEvents, IAudioSessionEvents_Impl,
            IAudioSessionManager2, IAudioSessionNotification, IAudioSessionNotification_Impl,
            IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl,
            ISimpleAudioVolume, MMDeviceEnumerator, eConsole, eRender,
        },
        System::{
            Com::{
                CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateGuid, CoCreateInstance, CoInitializeEx,
                CoTaskMemFree, CoUninitialize,
            },
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
        },
    },
    core::{BOOL, GUID, HRESULT, HSTRING, Interface, PCWSTR, PWSTR, Ref, Result as WinResult, implement},
};

use super::{
    DuckingWorkerHandle, MixerError, RecoveryEntry, RecoveryStore, SessionInfo, SessionMixer,
    WorkerMsg,
};
use crate::desktop::config::duck_recovery_path;

/// Fallback event context GUID if `CoCreateGuid` fails.
const FALLBACK_EVENT_CONTEXT: GUID = GUID::from_u128(0x7c8e4b2a_91d3_4f65_a80e_3d1f9b6e2c41);

/// COM `IAudioSessionControl` handed to `IAudioSessionNotification::OnSessionCreated`
/// on an AudioSrv MTA callback thread and transferred directly to our MTA worker.
///
/// # Safety
/// Both the AudioSrv callback thread and our dedicated worker thread reside in
/// the process's single MTA (enforced by [`MtaApartment::enter`], which refuses
/// `RPC_E_CHANGED_MODE`). In MTA, raw COM interface pointers are valid across
/// all MTA threads without marshaling.
pub struct MtaSessionControl(IAudioSessionControl);

// SAFETY: only constructed from `OnSessionCreated` while our worker holds a
// verified MTA apartment (`MtaApartment::enter` succeeded with `S_OK`/`S_FALSE`).
unsafe impl Send for MtaSessionControl {}

/// Atomic file-backed write-ahead crash-recovery store for lowered sessions.
///
/// Returns `Err` on any filesystem failure so the engine never attenuates a
/// session without a durable recovery record on disk.
pub struct FileRecoveryStore {
    path: PathBuf,
}

impl FileRecoveryStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl RecoveryStore for FileRecoveryStore {
    fn load(&self) -> Vec<RecoveryEntry> {
        let Ok(raw) = fs::read_to_string(&self.path) else {
            return Vec::new();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    fn save(&mut self, entries: &[RecoveryEntry]) -> Result<(), String> {
        if entries.is_empty() {
            self.clear();
            return Ok(());
        }
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Could not create ducking recovery directory: {e}"))?;
        }
        let json = serde_json::to_string(entries)
            .map_err(|e| format!("Could not encode ducking recovery journal: {e}"))?;
        let tmp = self.path.with_extension("json.tmp");
        let write_res = (|| -> std::io::Result<()> {
            let mut file = fs::File::create(&tmp)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, &self.path)
        })();
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(format!("Could not save ducking recovery journal: {err}"));
        }
        Ok(())
    }

    fn clear(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_file(self.path.with_extension("json.tmp"));
    }
}

/// Handle owned by the desktop event loop to drive the Windows WASAPI ducking worker.
pub struct DuckingController {
    inner: DuckingWorkerHandle<MtaSessionControl>,
}

impl DuckingController {
    /// Starts the dedicated COM MTA ducking worker thread.
    ///
    /// Reports `is_available() == true` only when MTA COM initialization
    /// (`S_OK` or `S_FALSE`) and `MMDeviceEnumerator` creation both succeed.
    pub fn start(initial_duck_percent: u8, excluded_roots: Vec<u32>) -> Self {
        let inner = DuckingWorkerHandle::start_with(
            initial_duck_percent,
            || MtaApartment::enter().map_err(|_| ()),
            move |tx| WasapiMixer::new(tx, excluded_roots).map_err(|_| ()),
            || FileRecoveryStore::new(duck_recovery_path()),
        );
        Self { inner }
    }

    pub fn is_available(&self) -> bool {
        self.inner.is_available()
    }

    /// Posts a remote-speech edge in strict FIFO order.
    pub fn set_remote_speech(&self, active: bool) {
        self.inner.set_remote_speech(active);
    }

    /// The page's edge, with the release hold (rc.3 F-05).
    pub fn set_remote_speech_held(&self, active: bool) {
        self.inner.set_remote_speech_held(active);
    }

    /// Enqueues a `duckPercent` change and invokes `on_done` only after the
    /// worker applies it (or immediately with `Err` if unavailable / stopped).
    pub fn set_duck_percent_async(
        &self,
        percent: u8,
        on_done: impl FnOnce(Result<(), String>) + Send + 'static,
    ) {
        self.inner.set_duck_percent_async(percent, on_done);
    }

    /// Best-effort rollback helper if disk persistence fails after worker apply.
    pub fn set_duck_percent_fire_and_forget(&self, percent: u8) {
        self.inner.set_duck_percent_fire_and_forget(percent);
    }

    /// Updates the set of root PIDs excluded from ducking (Noise + WebView2).
    pub fn set_excluded_roots(&self, roots: Vec<u32>) {
        self.inner.set_excluded_roots(roots);
    }

    /// Synchronously restores every lowered session and stops the worker thread.
    pub fn shutdown(&mut self) {
        self.inner.shutdown();
    }
}

/// RAII COM MTA guard enforcing Microsoft's `CoInitializeEx` balance contract:
/// - `S_OK` and `S_FALSE` succeed and BOTH call `uninit` (`CoUninitialize`) on drop.
/// - `RPC_E_CHANGED_MODE` and all other HRESULTs fail and do NOT call `uninit`.
struct MtaApartment<U: FnOnce()> {
    uninit: Option<U>,
}

impl MtaApartment<fn()> {
    fn enter() -> Result<Self, HRESULT> {
        enter_mta_with(
            || {
                // SAFETY: enters the process MTA on our dedicated worker thread.
                unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            },
            (|| {
                // SAFETY: balanced with a successful `S_OK` or `S_FALSE`
                // `CoInitializeEx` on the same thread.
                unsafe { CoUninitialize() };
            }) as fn(),
        )
    }
}

fn enter_mta_with<F, U>(init: F, uninit: U) -> Result<MtaApartment<U>, HRESULT>
where
    F: FnOnce() -> HRESULT,
    U: FnOnce(),
{
    let hr = init();
    if hr == S_OK || hr == S_FALSE {
        Ok(MtaApartment {
            uninit: Some(uninit),
        })
    } else {
        Err(hr)
    }
}

impl<U: FnOnce()> Drop for MtaApartment<U> {
    fn drop(&mut self) {
        if let Some(uninit) = self.uninit.take() {
            uninit();
        }
    }
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        // SAFETY: closes our owned Toolhelp snapshot handle once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn owned_pwstr(raw: PWSTR) -> Option<String> {
    if raw.is_null() {
        return None;
    }
    // SAFETY: WASAPI allocates returned PWSTRs via CoTaskMemAlloc.
    let text = unsafe { raw.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(raw.0.cast())) };
    text
}

fn pcwstr_to_option(raw: &PCWSTR) -> Option<String> {
    if raw.is_null() {
        return None;
    }
    // SAFETY: borrowed NUL-terminated UTF-16 string from COM callback.
    unsafe { raw.to_string() }.ok().filter(|s| !s.is_empty())
}

fn snapshot_process_parents() -> HashMap<u32, u32> {
    let mut map = HashMap::new();
    // SAFETY: standard Win32 Toolhelp process enumeration; handle closed via HandleGuard.
    let Ok(handle) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return map;
    };
    let _guard = HandleGuard(handle);
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: entry.dwSize is initialized to size_of::<PROCESSENTRY32W>().
    if unsafe { Process32FirstW(handle, &mut entry) }.is_ok() {
        loop {
            map.insert(entry.th32ProcessID, entry.th32ParentProcessID);
            if unsafe { Process32NextW(handle, &mut entry) }.is_err() {
                break;
            }
        }
    }
    map
}

#[implement(IMMNotificationClient)]
struct DeviceNotificationClient {
    tx: mpsc::Sender<WorkerMsg<MtaSessionControl>>,
}

impl IMMNotificationClient_Impl for DeviceNotificationClient_Impl {
    fn OnDeviceStateChanged(&self, _pwstrdeviceid: &PCWSTR, dwnewstate: DEVICE_STATE) -> WinResult<()> {
        if dwnewstate != DEVICE_STATE_ACTIVE {
            let _ = self.tx.send(WorkerMsg::RefreshEndpoint);
        }
        Ok(())
    }

    fn OnDeviceAdded(&self, _pwstrdeviceid: &PCWSTR) -> WinResult<()> {
        Ok(())
    }

    fn OnDeviceRemoved(&self, _pwstrdeviceid: &PCWSTR) -> WinResult<()> {
        let _ = self.tx.send(WorkerMsg::RefreshEndpoint);
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        role: ERole,
        pwstrdefaultdeviceid: &PCWSTR,
    ) -> WinResult<()> {
        if flow == eRender && role == eConsole {
            let new_ep = pcwstr_to_option(pwstrdefaultdeviceid);
            let _ = self.tx.send(WorkerMsg::EndpointChanged(new_ep));
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _pwstrdeviceid: &PCWSTR, _key: &PROPERTYKEY) -> WinResult<()> {
        Ok(())
    }
}

#[implement(IAudioSessionNotification)]
struct SessionNotificationClient {
    endpoint_id: String,
    tx: mpsc::Sender<WorkerMsg<MtaSessionControl>>,
}

impl IAudioSessionNotification_Impl for SessionNotificationClient_Impl {
    fn OnSessionCreated(&self, newsession: Ref<IAudioSessionControl>) -> WinResult<()> {
        // Blocker 1: AddRef the exact IAudioSessionControl handed to this
        // callback and forward it to the MTA worker without re-entering WASAPI
        // or relying on GetSessionEnumerator (which Microsoft documents may
        // omit newly created sessions).
        if let Some(ctrl) = newsession.as_ref() {
            let _ = self.tx.send(WorkerMsg::SessionCreated {
                endpoint_id: self.endpoint_id.clone(),
                session: MtaSessionControl(ctrl.clone()),
            });
        } else {
            let _ = self.tx.send(WorkerMsg::SessionsChanged(self.endpoint_id.clone()));
        }
        Ok(())
    }
}

#[implement(IAudioSessionEvents)]
struct SessionEventsClient {
    endpoint_id: String,
    session_id: String,
    event_context: GUID,
    tx: mpsc::Sender<WorkerMsg<MtaSessionControl>>,
}

impl IAudioSessionEvents_Impl for SessionEventsClient_Impl {
    fn OnDisplayNameChanged(
        &self,
        _newdisplayname: &PCWSTR,
        _eventcontext: *const GUID,
    ) -> WinResult<()> {
        Ok(())
    }

    fn OnIconPathChanged(
        &self,
        _newiconpath: &PCWSTR,
        _eventcontext: *const GUID,
    ) -> WinResult<()> {
        Ok(())
    }

    fn OnSimpleVolumeChanged(
        &self,
        newvolume: f32,
        newmute: BOOL,
        eventcontext: *const GUID,
    ) -> WinResult<()> {
        // SAFETY: null-checked before dereferencing the GUID pointer provided by AudioSrv.
        let from_self = !eventcontext.is_null() && unsafe { *eventcontext == self.event_context };
        let _ = self.tx.send(WorkerMsg::VolumeChanged {
            endpoint_id: self.endpoint_id.clone(),
            session_id: self.session_id.clone(),
            volume: newvolume,
            muted: newmute.as_bool(),
            from_self,
        });
        Ok(())
    }

    fn OnChannelVolumeChanged(
        &self,
        _channelcount: u32,
        _newchannelvolumearray: *const f32,
        _changedchannel: u32,
        _eventcontext: *const GUID,
    ) -> WinResult<()> {
        Ok(())
    }

    fn OnGroupingParamChanged(
        &self,
        _newgroupingparam: *const GUID,
        _eventcontext: *const GUID,
    ) -> WinResult<()> {
        Ok(())
    }

    fn OnStateChanged(&self, newstate: AudioSessionState) -> WinResult<()> {
        if newstate == AudioSessionStateExpired {
            let _ = self.tx.send(WorkerMsg::SessionExpired {
                endpoint_id: self.endpoint_id.clone(),
                session_id: self.session_id.clone(),
            });
        }
        Ok(())
    }

    fn OnSessionDisconnected(&self, _disconnectreason: AudioSessionDisconnectReason) -> WinResult<()> {
        let _ = self.tx.send(WorkerMsg::SessionDisconnected {
            endpoint_id: self.endpoint_id.clone(),
            session_id: self.session_id.clone(),
        });
        Ok(())
    }
}

struct SessionHandle {
    control: IAudioSessionControl2,
    volume: ISimpleAudioVolume,
    events: IAudioSessionEvents,
}

impl Drop for SessionHandle {
    fn drop(&mut self) {
        // SAFETY: unregisters our own event callback from the session control.
        unsafe {
            let _ = self.control.UnregisterAudioSessionNotification(&self.events);
        }
    }
}

struct EndpointHandles {
    manager: IAudioSessionManager2,
    session_notif: IAudioSessionNotification,
    sessions: HashMap<String, SessionHandle>,
}

impl Drop for EndpointHandles {
    fn drop(&mut self) {
        self.sessions.clear();
        // SAFETY: unregisters our own session-creation notification from the manager.
        unsafe {
            let _ = self.manager.UnregisterSessionNotification(&self.session_notif);
        }
    }
}

struct WasapiMixer {
    enumerator: IMMDeviceEnumerator,
    device_notif: IMMNotificationClient,
    tx: mpsc::Sender<WorkerMsg<MtaSessionControl>>,
    event_context: GUID,
    excluded_roots: Vec<u32>,
    parent_map: HashMap<u32, u32>,
    endpoints: HashMap<String, EndpointHandles>,
}

impl WasapiMixer {
    fn new(
        tx: mpsc::Sender<WorkerMsg<MtaSessionControl>>,
        excluded_roots: Vec<u32>,
    ) -> WinResult<Self> {
        // SAFETY: creates the standard Core Audio device enumerator on our MTA thread.
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }?;
        let device_notif: IMMNotificationClient =
            DeviceNotificationClient { tx: tx.clone() }.into();
        // SAFETY: registers our notification client; unregistered in Drop.
        unsafe { enumerator.RegisterEndpointNotificationCallback(&device_notif) }?;
        // SAFETY: CoCreateGuid generates a fresh process-unique event context GUID.
        let event_context = unsafe { CoCreateGuid() }.unwrap_or(FALLBACK_EVENT_CONTEXT);
        Ok(Self {
            enumerator,
            device_notif,
            tx,
            event_context,
            excluded_roots,
            parent_map: HashMap::new(),
            endpoints: HashMap::new(),
        })
    }

    fn ensure_endpoint(&mut self, endpoint_id: &str) -> Result<(), MixerError> {
        if !self.endpoints.contains_key(endpoint_id) {
            let id_w = HSTRING::from(endpoint_id);
            // SAFETY: queries and activates the session manager on the named render endpoint.
            let device = unsafe { self.enumerator.GetDevice(&id_w) }
                .map_err(|_| MixerError::Unavailable)?;
            let manager: IAudioSessionManager2 = unsafe { device.Activate(CLSCTX_ALL, None) }
                .map_err(|_| MixerError::Unavailable)?;
            let session_notif: IAudioSessionNotification = SessionNotificationClient {
                endpoint_id: endpoint_id.to_owned(),
                tx: self.tx.clone(),
            }
            .into();
            unsafe {
                let _ = manager.RegisterSessionNotification(&session_notif);
            }
            self.endpoints.insert(
                endpoint_id.to_owned(),
                EndpointHandles {
                    manager,
                    session_notif,
                    sessions: HashMap::new(),
                },
            );
        }
        Ok(())
    }

    /// Inspects one `IAudioSessionControl`, registers `IAudioSessionEvents`
    /// BEFORE reading its initial master volume (Blocker 9), and returns
    /// `SessionInfo` with `volume: Option<f32>` (never fabricating `1.0`).
    fn inspect_control(
        endpoint_id: &str,
        control: &IAudioSessionControl,
        ep: &mut EndpointHandles,
        tx: &mpsc::Sender<WorkerMsg<MtaSessionControl>>,
        event_context: GUID,
        excluded_roots: &[u32],
        parent_map: &HashMap<u32, u32>,
    ) -> Option<SessionInfo> {
        let control2 = control.cast::<IAudioSessionControl2>().ok()?;
        let volume_iface = control2.cast::<ISimpleAudioVolume>().ok()?;
        let session_id = unsafe { control2.GetSessionInstanceIdentifier() }
            .ok()
            .and_then(owned_pwstr)?;
        let persistent_id = unsafe { control2.GetSessionIdentifier() }
            .ok()
            .and_then(owned_pwstr)
            .filter(|s| !s.is_empty());
        let state = unsafe { control2.GetState() }.unwrap_or(AudioSessionStateExpired);
        let expired = state == AudioSessionStateExpired;
        let is_system_sounds = unsafe { control2.IsSystemSoundsSession() } == S_OK;
        let pid = unsafe { control2.GetProcessId() }.unwrap_or(0);

        // Subscribe BEFORE reading GetMasterVolume so an external edit
        // interleaved right before/during the read is never missed.
        if !expired {
            let excluded = is_system_sounds
                || super::is_in_excluded_tree(pid, excluded_roots, parent_map);
            if !excluded && !ep.sessions.contains_key(&session_id) {
                let events: IAudioSessionEvents = SessionEventsClient {
                    endpoint_id: endpoint_id.to_owned(),
                    session_id: session_id.clone(),
                    event_context,
                    tx: tx.clone(),
                }
                .into();
                if unsafe { control2.RegisterAudioSessionNotification(&events) }.is_ok() {
                    ep.sessions.insert(
                        session_id.clone(),
                        SessionHandle {
                            control: control2,
                            volume: volume_iface.clone(),
                            events,
                        },
                    );
                }
            }
        }

        // Blocker 9: failed or non-finite GetMasterVolume yields None (never 1.0).
        let volume = unsafe { volume_iface.GetMasterVolume() }
            .ok()
            .filter(|v| v.is_finite());
        let muted = unsafe { volume_iface.GetMute() }
            .map(BOOL::as_bool)
            .unwrap_or(false);

        Some(SessionInfo {
            id: session_id,
            persistent_id,
            pid,
            is_system_sounds,
            expired,
            volume,
            muted,
        })
    }
}

impl Drop for WasapiMixer {
    fn drop(&mut self) {
        self.endpoints.clear();
        // SAFETY: unregisters our device notification callback before releasing enumerator.
        unsafe {
            let _ = self
                .enumerator
                .UnregisterEndpointNotificationCallback(&self.device_notif);
        }
    }
}

impl SessionMixer for WasapiMixer {
    type AnnouncedSession = MtaSessionControl;

    fn active_endpoint(&mut self) -> Option<String> {
        // SAFETY: queries the current Windows default render endpoint (console role).
        let device = unsafe { self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }.ok()?;
        let raw = unsafe { device.GetId() }.ok()?;
        owned_pwstr(raw)
    }

    fn sessions(&mut self, endpoint_id: &str) -> Result<Vec<SessionInfo>, MixerError> {
        self.parent_map = snapshot_process_parents();
        self.ensure_endpoint(endpoint_id)?;
        let tx = self.tx.clone();
        let event_context = self.event_context;
        let excluded_roots = &self.excluded_roots;
        let parent_map = &self.parent_map;
        let ep = self
            .endpoints
            .get_mut(endpoint_id)
            .ok_or(MixerError::Unavailable)?;

        // Calling GetSessionEnumerator also activates delivery of
        // IAudioSessionNotification callbacks on this manager.
        // SAFETY: COM calls on our active IAudioSessionManager2 on our MTA thread.
        let enumerator =
            unsafe { ep.manager.GetSessionEnumerator() }.map_err(|_| MixerError::Unavailable)?;
        let count = unsafe { enumerator.GetCount() }.map_err(|_| MixerError::IoFailed)?;
        let mut out = Vec::with_capacity(count.max(0) as usize);

        for i in 0..count {
            let Ok(control) = (unsafe { enumerator.GetSession(i) }) else {
                continue;
            };
            if let Some(info) = Self::inspect_control(
                endpoint_id,
                &control,
                ep,
                &tx,
                event_context,
                excluded_roots,
                parent_map,
            ) {
                out.push(info);
            }
        }

        // Note: do NOT prune `ep.sessions` here — Blocker 1 & Blocker 8 require
        // keeping handles adopted from OnSessionCreated (which the enumerator
        // may omit) and expired session controls that can still restore
        // Windows' persisted per-app volume until disconnected or released.
        Ok(out)
    }

    fn adopt_announced_session(
        &mut self,
        endpoint_id: &str,
        announced: Self::AnnouncedSession,
    ) -> Result<Option<SessionInfo>, MixerError> {
        self.parent_map = snapshot_process_parents();
        self.ensure_endpoint(endpoint_id)?;
        let tx = self.tx.clone();
        let event_context = self.event_context;
        let excluded_roots = &self.excluded_roots;
        let parent_map = &self.parent_map;
        let ep = self
            .endpoints
            .get_mut(endpoint_id)
            .ok_or(MixerError::Unavailable)?;
        Ok(Self::inspect_control(
            endpoint_id,
            &announced.0,
            ep,
            &tx,
            event_context,
            excluded_roots,
            parent_map,
        ))
    }

    fn get_volume(&mut self, endpoint_id: &str, session_id: &str) -> Result<f32, MixerError> {
        let ep = self
            .endpoints
            .get(endpoint_id)
            .ok_or(MixerError::Unavailable)?;
        let handle = ep.sessions.get(session_id).ok_or(MixerError::Unavailable)?;
        // SAFETY: queries live master volume on our cached ISimpleAudioVolume.
        let vol = unsafe { handle.volume.GetMasterVolume() }.map_err(|_| MixerError::IoFailed)?;
        if vol.is_finite() {
            Ok(vol)
        } else {
            Err(MixerError::IoFailed)
        }
    }

    fn set_volume(
        &mut self,
        endpoint_id: &str,
        session_id: &str,
        volume: f32,
    ) -> Result<(), MixerError> {
        if !volume.is_finite() {
            return Err(MixerError::IoFailed);
        }
        let clamped = volume.clamp(0.0, 1.0);
        let ep = self
            .endpoints
            .get(endpoint_id)
            .ok_or(MixerError::Unavailable)?;
        let handle = ep.sessions.get(session_id).ok_or(MixerError::Unavailable)?;
        // SAFETY: sets only master volume (never mute) tagged with our event_context GUID.
        unsafe { handle.volume.SetMasterVolume(clamped, &self.event_context) }
            .map_err(|_| MixerError::IoFailed)
    }

    fn is_noise_process(&mut self, pid: u32) -> bool {
        if self.parent_map.is_empty() {
            self.parent_map = snapshot_process_parents();
        }
        super::is_in_excluded_tree(pid, &self.excluded_roots, &self.parent_map)
    }

    fn set_excluded_roots(&mut self, roots: Vec<u32>) {
        self.excluded_roots = roots;
    }

    fn release_endpoint(&mut self, endpoint_id: &str) {
        self.endpoints.remove(endpoint_id);
    }

    fn release_session(&mut self, endpoint_id: &str, session_id: &str) {
        if let Some(ep) = self.endpoints.get_mut(endpoint_id) {
            ep.sessions.remove(session_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use windows::Win32::Foundation::{E_FAIL, RPC_E_CHANGED_MODE};

    /// Pure filesystem test of `FileRecoveryStore` in a temporary directory.
    /// Touches no real audio devices or real `%LOCALAPPDATA%`.
    #[test]
    fn file_recovery_store_roundtrips_errors_and_clears_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("duck-recovery.json");
        let mut store = FileRecoveryStore::new(path.clone());

        assert!(store.load().is_empty());

        let entries = vec![
            RecoveryEntry {
                endpoint_id: "{0.0.0.00000000}.{ep1}".into(),
                session_id: "sess-1".into(),
                persistent_id: Some("app:game".into()),
                base_volume: 0.8,
                applied_volume: 0.4,
                previous_applied_volume: Some(0.64),
                excluded_sibling_ids: vec!["sess-sibling".into()],
            },
            RecoveryEntry {
                endpoint_id: "{0.0.0.00000000}.{ep1}".into(),
                session_id: "sess-2".into(),
                persistent_id: None,
                base_volume: 0.5,
                applied_volume: 0.25,
                previous_applied_volume: None,
                excluded_sibling_ids: Vec::new(),
            },
        ];
        store.save(&entries).unwrap();
        assert!(path.exists());
        assert!(!path.with_extension("json.tmp").exists());
        assert_eq!(store.load(), entries);

        store.clear();
        assert!(!path.exists());
        assert!(store.load().is_empty());

        // Blocker 5: save failure returns Err (e.g. target path is an existing directory).
        let bad_path = dir.path().join("unwritable-dir");
        fs::create_dir_all(&bad_path).unwrap();
        let mut bad_store = FileRecoveryStore::new(bad_path);
        assert!(bad_store.save(&entries).is_err());
    }

    /// Blocker 11: `enter_mta_with` balances `CoUninitialize` on both `S_OK`
    /// and `S_FALSE`, and refuses `RPC_E_CHANGED_MODE` and error HRESULTs
    /// without invoking `CoUninitialize` or constructing the mixer.
    #[test]
    fn blocker_11_com_mta_init_rejects_changed_mode_and_balances_s_false() {
        for ok_hr in [S_OK, S_FALSE] {
            let uninit_calls = Arc::new(AtomicUsize::new(0));
            let uninit_clone = Arc::clone(&uninit_calls);
            {
                let guard = enter_mta_with(
                    move || ok_hr,
                    move || {
                        uninit_clone.fetch_add(1, Ordering::SeqCst);
                    },
                );
                assert!(guard.is_ok(), "HRESULT {ok_hr:?} must succeed");
                assert_eq!(uninit_calls.load(Ordering::SeqCst), 0);
            }
            assert_eq!(
                uninit_calls.load(Ordering::SeqCst),
                1,
                "HRESULT {ok_hr:?} must balance with CoUninitialize on drop"
            );
        }

        for fail_hr in [RPC_E_CHANGED_MODE, E_FAIL] {
            let uninit_calls = Arc::new(AtomicUsize::new(0));
            let uninit_clone = Arc::clone(&uninit_calls);
            let res = enter_mta_with(
                move || fail_hr,
                move || {
                    uninit_clone.fetch_add(1, Ordering::SeqCst);
                },
            );
            assert!(res.is_err(), "HRESULT {fail_hr:?} must fail");
            assert_eq!(
                uninit_calls.load(Ordering::SeqCst),
                0,
                "failed CoInitializeEx ({fail_hr:?}) must NOT call CoUninitialize"
            );
        }

        // Full worker path with injected `RPC_E_CHANGED_MODE`:
        // mixer factory is never invoked and `is_available()` is false.
        let factory_calls = Arc::new(AtomicUsize::new(0));
        let factory_clone = Arc::clone(&factory_calls);
        struct DummyMixer;
        impl SessionMixer for DummyMixer {
            type AnnouncedSession = ();
            fn active_endpoint(&mut self) -> Option<String> { None }
            fn sessions(&mut self, _: &str) -> Result<Vec<SessionInfo>, MixerError> { Ok(vec![]) }
            fn adopt_announced_session(&mut self, _: &str, _: ()) -> Result<Option<SessionInfo>, MixerError> { Ok(None) }
            fn get_volume(&mut self, _: &str, _: &str) -> Result<f32, MixerError> { Err(MixerError::Unavailable) }
            fn set_volume(&mut self, _: &str, _: &str, _: f32) -> Result<(), MixerError> { Err(MixerError::Unavailable) }
            fn is_noise_process(&mut self, _: u32) -> bool { false }
        }
        struct DummyStore;
        impl RecoveryStore for DummyStore {
            fn load(&self) -> Vec<RecoveryEntry> { vec![] }
            fn save(&mut self, _: &[RecoveryEntry]) -> Result<(), String> { Ok(()) }
            fn clear(&mut self) {}
        }

        let handle = DuckingWorkerHandle::<()>::start_with(
            50,
            || enter_mta_with(|| RPC_E_CHANGED_MODE, || {}).map_err(|_| ()),
            move |_| {
                factory_clone.fetch_add(1, Ordering::SeqCst);
                Ok(DummyMixer)
            },
            || DummyStore,
        );
        assert!(!handle.is_available());
        assert_eq!(factory_calls.load(Ordering::SeqCst), 0);
    }
}
