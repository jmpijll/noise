use super::{
    AtomicBool, AtomicU64, CHANNELS, Context, Duration, Instant, Ordering, Packetizer, PcmFrame,
    Result, SAMPLE_RATE, Source, anyhow, ensure, mpsc,
};
use std::{mem::ManuallyDrop, ptr};
use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_ACCESS_DENIED, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Media::Audio::*,
        System::{
            Com::{
                BLOB, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize, StructuredStorage::*,
            },
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Threading::{CreateEventW, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
            Variant::VT_BLOB,
        },
    },
    core::{HRESULT, Interface, implement},
};

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Completion(mpsc::Sender<()>);
impl IActivateAudioInterfaceCompletionHandler_Impl for Completion_Impl {
    fn ActivateCompleted(
        &self,
        _operation: windows::core::Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}
struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Windows' process-loopback activation answers on `completed`; wait up to
/// `limit`, giving up within 10 ms once `stop` is set (a cancelled open,
/// WP14 round 2).
fn wait_activation(completed: &mpsc::Receiver<()>, stop: &AtomicBool, limit: Duration) -> Result<()> {
    let deadline = Instant::now() + limit;
    loop {
        if stop.load(Ordering::Acquire) {
            return Err(anyhow!("audio capture cancelled"));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        match completed.recv_timeout(left.min(Duration::from_millis(10))) {
            Ok(()) => return Ok(()),
            Err(mpsc::RecvTimeoutError::Timeout) if !left.is_zero() => {}
            Err(error) => return Err(error).context("waiting for process-loopback activation"),
        }
    }
}

fn activate_process_loopback(source: Source, stop: &AtomicBool) -> Result<IAudioClient> {
    let (pid, mode) = match source {
        Source::ProcessTree(pid) => (pid, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE),
        Source::SystemExceptNoise => (
            std::process::id(),
            PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
        ),
        Source::SystemExceptTree(pid) => (pid, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE),
    };
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: mode,
            },
        },
    };
    // The blob borrows params. PropVariantClear would free this stack pointer.
    let variant = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: std::mem::size_of_val(&params) as u32,
                        pBlobData: ptr::from_mut(&mut params).cast(),
                    },
                },
                ..Default::default()
            }),
        },
    });
    let (tx, rx) = mpsc::channel();
    let completion: IActivateAudioInterfaceCompletionHandler = Completion(tx).into();
    let operation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*variant),
            &completion,
        )
    }
    .context("activate Windows process loopback")?;
    wait_activation(&rx, stop, Duration::from_secs(10))?;
    let mut status = HRESULT(0);
    let mut interface = None;
    unsafe { operation.GetActivateResult(&mut status, &mut interface) }?;
    status
        .ok()
        .context("Windows process-loopback activation result")?;
    Ok(interface
        .context("Windows returned no audio client")?
        .cast()?)
}

fn activate(source: Source, stop: &AtomicBool) -> Result<IAudioClient> {
    match activate_process_loopback(source, stop) {
        Ok(client) => Ok(client),
        Err(err) => {
            // Never widen silently to a device-wide loopback endpoint: that
            // would capture Noise's own voice call and chime playback. Leave
            // system audio off and let the share bridge report the notice.
            if matches!(source, Source::SystemExceptNoise | Source::SystemExceptTree(_)) {
                eprintln!(
                    "System audio can't exclude Noise on this Windows version ({err:#}); leaving system audio off so your call's voices are not included"
                );
            }
            Err(err)
        }
    }
}

/// Initialize an audio client with `base_flags | extra_flag`; if `Initialize`
/// fails, drop the failed client and activate a fresh one before retrying with
/// `base_flags` alone.
fn initialize_with_fallback<C, E: std::fmt::Display>(
    mut activate_client: impl FnMut() -> Result<C>,
    mut init_client: impl FnMut(&C, u32) -> std::result::Result<(), E>,
    base_flags: u32,
    extra_flag: u32,
) -> Result<C> {
    let client = activate_client()?;
    match init_client(&client, base_flags | extra_flag) {
        Ok(()) => Ok(client),
        Err(err) => {
            eprintln!(
                "WASAPI Initialize with SRC_DEFAULT_QUALITY failed ({err}); activating a fresh IAudioClient without it"
            );
            drop(client);
            let fresh = activate_client()?;
            init_client(&fresh, base_flags)
                .map_err(|e| anyhow!("WASAPI Initialize retry failed: {e}"))?;
            Ok(fresh)
        }
    }
}

/// How often a protected process (where `OpenProcess(PROCESS_SYNCHRONIZE)`
/// returns `ERROR_ACCESS_DENIED`) is verified via a Toolhelp32 snapshot.
const SNAPSHOT_POLL_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, PartialEq, Eq)]
struct SnapshotIdentity {
    pid: u32,
    exe_name: String,
    parent_pid: u32,
}

enum ProcessWatch<H = Handle> {
    Handle(H),
    Snapshot {
        identity: SnapshotIdentity,
        last_checked: Instant,
    },
}

fn wide_name(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end]).to_ascii_lowercase()
}

fn snapshot_process_identity(pid: u32) -> Option<SnapshotIdentity> {
    if pid == 0 {
        return None;
    }
    // SAFETY: initialized PROCESSENTRY32W; snapshot handle is closed on every path.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let _guard = Handle(snap);
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snap, &mut entry).is_ok();
        while more {
            if entry.th32ProcessID == pid {
                let exe_name = wide_name(&entry.szExeFile);
                if exe_name.is_empty() {
                    return None;
                }
                return Some(SnapshotIdentity {
                    pid,
                    exe_name,
                    parent_pid: entry.th32ParentProcessID,
                });
            }
            more = Process32NextW(snap, &mut entry).is_ok();
        }
        None
    }
}

/// Resolve how to watch a target process for exit. Anti-cheat drivers such as
/// Riot Vanguard strip `PROCESS_SYNCHRONIZE` with `ERROR_ACCESS_DENIED` while
/// WASAPI `ActivateAudioInterfaceAsync` (inside AudioSrv) still succeeds. On
/// `ERROR_ACCESS_DENIED` only, fall back to a snapshot identity bound to
/// `(pid, exe_name, parent_pid)` so PID reuse cannot masquerade as the game.
fn resolve_process_watch<H, E>(
    pid: u32,
    now: Instant,
    open: impl FnOnce(u32) -> std::result::Result<H, (HRESULT, E)>,
    snapshot: impl FnOnce(u32) -> Option<SnapshotIdentity>,
) -> Result<ProcessWatch<H>>
where
    E: std::fmt::Display,
{
    match open(pid) {
        Ok(handle) => Ok(ProcessWatch::Handle(handle)),
        Err((code, _)) if code == HRESULT::from_win32(ERROR_ACCESS_DENIED.0) => {
            let identity = snapshot(pid)
                .filter(|id| id.pid == pid && !id.exe_name.is_empty())
                .context("protected target process not found in process snapshot")?;
            Ok(ProcessWatch::Snapshot {
                identity,
                last_checked: now,
            })
        }
        Err((_, err)) => Err(anyhow!("open selected game process: {err}")),
    }
}

fn snapshot_watch_exited(
    identity: &SnapshotIdentity,
    last_checked: &mut Instant,
    now: Instant,
    snapshot: impl FnOnce(u32) -> Option<SnapshotIdentity>,
) -> bool {
    if now.saturating_duration_since(*last_checked) < SNAPSHOT_POLL_INTERVAL {
        return false;
    }
    *last_checked = now;
    snapshot(identity.pid).as_ref() != Some(identity)
}

impl ProcessWatch<Handle> {
    fn open(pid: u32) -> Result<Self> {
        resolve_process_watch(
            pid,
            Instant::now(),
            |p| {
                unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, p) }
                    .map(Handle)
                    .map_err(|e| (e.code(), e))
            },
            snapshot_process_identity,
        )
    }

    fn exited(&mut self) -> bool {
        match self {
            Self::Handle(p) => unsafe { WaitForSingleObject(p.0, 0) == WAIT_OBJECT_0 },
            Self::Snapshot {
                identity,
                last_checked,
            } => snapshot_watch_exited(identity, last_checked, Instant::now(), snapshot_process_identity),
        }
    }
}

pub(super) fn run(
    source: Source,
    tx: mpsc::SyncSender<PcmFrame>,
    ready: mpsc::Sender<()>,
    stop: &AtomicBool,
    dropped: &AtomicU64,
) -> Result<()> {
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
    let _apartment = Apartment;
    let mut process = if let Source::ProcessTree(pid) = source {
        Some(ProcessWatch::open(pid)?)
    } else {
        None
    };
    let format = WAVEFORMATEX {
        wFormatTag: 1,
        nChannels: CHANNELS as u16,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * 4,
        nBlockAlign: 4,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    let event = Handle(unsafe { CreateEventW(None, false, false, None) }?);
    let base_flags = AUDCLNT_STREAMFLAGS_LOOPBACK
        | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM;
    // Request Windows' high-quality windowed-sinc resampler so non-48 kHz
    // audio endpoints (44.1/96/192 kHz DACs & headsets) are not resampled with
    // linear interpolation. On failure, re-activate a fresh IAudioClient
    // before retrying without SRC_DEFAULT_QUALITY.
    let client = initialize_with_fallback(
        || activate(source, stop),
        |client, flags| unsafe {
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 0, 0, &format, None)
        },
        base_flags,
        AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    )?;
    let capture: IAudioCaptureClient = unsafe { client.GetService() }?;
    unsafe {
        client.SetEventHandle(event.0)?;
        client.Start()?;
    }
    let mut packetizer = Packetizer::default();
    let result = (|| -> Result<()> {
        ready.send(()).context("loopback source abandoned")?;
        drop(ready);
        while !stop.load(Ordering::Acquire) {
            if let Some(ref mut p) = process
                && p.exited()
            {
                anyhow::bail!("selected game process exited");
            }
            let wait = unsafe { WaitForSingleObject(event.0, 30) };
            if wait == WAIT_TIMEOUT {
                continue;
            }
            ensure!(wait == WAIT_OBJECT_0, "waiting for loopback packet failed");
            while !stop.load(Ordering::Acquire) && unsafe { capture.GetNextPacketSize() }? > 0 {
                let (mut data, mut frames, mut flags, mut device, mut qpc) =
                    (ptr::null_mut(), 0, 0, 0, 0);
                unsafe {
                    capture.GetBuffer(
                        &mut data,
                        &mut frames,
                        &mut flags,
                        Some(&mut device),
                        Some(&mut qpc),
                    )
                }?;
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                if !silent && data.is_null() && frames > 0 {
                    unsafe { capture.ReleaseBuffer(frames) }?;
                    anyhow::bail!("loopback returned a null PCM buffer");
                }
                if frames != 0 {
                    // PCM16 stereo is established by Initialize. The packet
                    // remains borrowed only until ReleaseBuffer below.
                    let samples = if silent {
                        None
                    } else {
                        Some(unsafe {
                            std::slice::from_raw_parts(
                                data.cast::<i16>(),
                                frames as usize * CHANNELS,
                            )
                        })
                    };
                    let clock =
                        (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0).then_some(qpc);
                    packetizer.push(
                        samples,
                        frames as usize,
                        device,
                        clock,
                        flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0,
                        |frame| {
                            if tx.try_send(frame).is_ok() {
                                true
                            } else {
                                dropped.fetch_add(1, Ordering::Relaxed);
                                false
                            }
                        },
                    );
                }
                unsafe { capture.ReleaseBuffer(frames) }?;
            }
        }
        Ok(())
    })();
    let stopped = unsafe { client.Stop() };
    result?;
    Ok(stopped?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WP14 round 2, blocker 10: a cancelled open stops waiting for the
    /// activation at once instead of after its 10 s limit.
    #[test]
    fn a_stopped_capture_stops_waiting_for_its_activation() {
        let (_completion, completed) = mpsc::channel::<()>();
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            flag.store(true, Ordering::Release);
        });
        let begun = Instant::now();
        let waited = wait_activation(&completed, &stop, Duration::from_secs(10));
        stopper.join().unwrap();
        assert!(waited.is_err());
        assert!(begun.elapsed() < Duration::from_secs(1), "{:?}", begun.elapsed());
        let (completion, completed) = mpsc::channel::<()>();
        completion.send(()).unwrap();
        assert!(wait_activation(&completed, &AtomicBool::new(false), Duration::from_secs(10)).is_ok());
        let begun = Instant::now();
        assert!(wait_activation(&completed, &AtomicBool::new(false), Duration::from_millis(30)).is_err());
        assert!(begun.elapsed() < Duration::from_secs(1));
    }

    /// W4: a retry after `Initialize` fails drops the failed client and
    /// activates a fresh one instead of reusing the failed object.
    #[test]
    fn initialize_retry_activates_a_fresh_client() {
        use std::sync::{Arc, Mutex};

        struct FakeClient {
            id: usize,
            events: Arc<Mutex<Vec<String>>>,
        }
        impl Drop for FakeClient {
            fn drop(&mut self) {
                self.events.lock().unwrap().push(format!("drop:{}", self.id));
            }
        }

        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let mut next_id = 0usize;
        let client = initialize_with_fallback(
            || {
                next_id += 1;
                events.lock().unwrap().push(format!("activate:{next_id}"));
                Ok(FakeClient { id: next_id, events: Arc::clone(&events) })
            },
            |c, flags| {
                events.lock().unwrap().push(format!("init:{}:{flags:#x}", c.id));
                if flags & 0x10 != 0 {
                    Err("rejected extra flag")
                } else {
                    Ok(())
                }
            },
            0x03,
            0x10,
        )
        .expect("retry succeeds on fresh client");

        assert_eq!(client.id, 2);
        let log = events.lock().unwrap().clone();
        assert_eq!(log, vec!["activate:1", "init:1:0x13", "drop:1", "activate:2", "init:2:0x3"]);
    }

    #[test]
    fn access_denied_falls_back_to_identity_checked_snapshot_and_detects_pid_reuse() {
        let t0 = Instant::now();
        let access_denied = HRESULT::from_win32(ERROR_ACCESS_DENIED.0);
        let invalid_param = HRESULT::from_win32(87);
        let id = SnapshotIdentity {
            pid: 4242,
            exe_name: "league of legends.exe".into(),
            parent_pid: 900,
        };

        // Non-access-denied failure must not fall back to snapshot.
        assert!(
            resolve_process_watch::<u32, _>(
                4242,
                t0,
                |_| Err((invalid_param, "invalid pid")),
                |_| Some(id.clone()),
            )
            .is_err()
        );

        // Access denied with missing process snapshot must fail.
        assert!(
            resolve_process_watch::<u32, _>(
                4242,
                t0,
                |_| Err((access_denied, "denied")),
                |_| None,
            )
            .is_err()
        );

        // Access denied with verified process snapshot succeeds and watches full identity.
        let watch = resolve_process_watch::<u32, _>(
            4242,
            t0,
            |_| Err((access_denied, "denied")),
            |_| Some(id.clone()),
        )
        .expect("snapshot fallback");
        let ProcessWatch::Snapshot {
            identity,
            mut last_checked,
        } = watch
        else {
            panic!("expected snapshot watch");
        };

        // Within poll interval: does not re-query or report exit.
        assert!(!snapshot_watch_exited(
            &identity,
            &mut last_checked,
            t0 + Duration::from_millis(100),
            |_| panic!("should be throttled"),
        ));

        // Same identity after interval -> still alive.
        let t1 = t0 + SNAPSHOT_POLL_INTERVAL;
        assert!(!snapshot_watch_exited(&identity, &mut last_checked, t1, |_| {
            Some(id.clone())
        }));

        // PID recycled by a different exe -> detected as exited.
        let t2 = t1 + SNAPSHOT_POLL_INTERVAL;
        assert!(snapshot_watch_exited(&identity, &mut last_checked, t2, |_| {
            Some(SnapshotIdentity {
                pid: 4242,
                exe_name: "notepad.exe".into(),
                parent_pid: 900,
            })
        }));

        // PID recycled by same exe under a different parent -> detected as exited.
        let t3 = t2 + SNAPSHOT_POLL_INTERVAL;
        assert!(snapshot_watch_exited(&identity, &mut last_checked, t3, |_| {
            Some(SnapshotIdentity {
                pid: 4242,
                exe_name: "league of legends.exe".into(),
                parent_pid: 901,
            })
        }));

        // Process vanished -> detected as exited.
        let t4 = t3 + SNAPSHOT_POLL_INTERVAL;
        assert!(snapshot_watch_exited(&identity, &mut last_checked, t4, |_| None));
    }
}
