use super::{
    AtomicBool, AtomicU64, CHANNELS, Context, Duration, Ordering, Packetizer, PcmFrame, Result,
    SAMPLE_RATE, Source, ensure, mpsc,
};
use std::{mem::ManuallyDrop, ptr};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Media::Audio::*,
        System::{
            Com::{
                BLOB, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize, StructuredStorage::*,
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

fn activate(source: Source) -> Result<IAudioClient> {
    let (pid, mode) = match source {
        Source::ProcessTree(pid) => (pid, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE),
        Source::SystemExceptNoise => (
            std::process::id(),
            PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
        ),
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
    // This activation uses a process-loopback virtual endpoint and never opens
    // a device-wide capture endpoint as a fallback.
    let operation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*variant),
            &completion,
        )
    }
    .context("activate Windows process loopback")?;
    rx.recv_timeout(Duration::from_secs(10))
        .context("waiting for process-loopback activation")?;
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

pub(super) fn run(
    source: Source,
    tx: mpsc::SyncSender<PcmFrame>,
    ready: mpsc::Sender<()>,
    stop: &AtomicBool,
    dropped: &AtomicU64,
) -> Result<()> {
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
    let _apartment = Apartment;
    let process = if let Source::ProcessTree(pid) = source {
        Some(Handle(
            unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }
                .context("open selected game process")?,
        ))
    } else {
        None
    };
    let client = activate(source)?;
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
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
            0,
            0,
            &format,
            None,
        )
    }?;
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
            if let Some(ref p) = process
                && unsafe { WaitForSingleObject(p.0, 0) } == WAIT_OBJECT_0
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
