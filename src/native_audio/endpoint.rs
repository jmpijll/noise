//! Explicit WASAPI endpoints. Each stream is owned by its opening audio thread.
//! Listing devices opens no streams. Opening a microphone and starting voice transmission are separate caller actions.
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{marker::PhantomData, rc::Rc};
use windows::{
    Win32::{
        Foundation::{PROPERTYKEY, RPC_E_CHANGED_MODE},
        Media::Audio::*,
        System::Com::{
            StructuredStorage::{PropVariantClear, PropVariantToStringAlloc},
            *,
        },
    },
    core::{GUID, HSTRING, Interface, PWSTR},
};
#[cfg(windows)]
use windows_sys::Win32::Media::{TIMERR_NOERROR, timeBeginPeriod, timeEndPeriod};

const FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};
const AEC: GUID = GUID::from_u128(0x6f64adbe_8211_11e2_8c70_2c27d7f001fa);

#[cfg(windows)]
struct TimerResolution;

#[cfg(windows)]
impl TimerResolution {
    fn one_millisecond() -> Option<Self> {
        // Only pair successful requests with timeEndPeriod.
        if unsafe { timeBeginPeriod(1) } == TIMERR_NOERROR {
            Some(Self)
        } else {
            None
        }
    }
}

#[cfg(windows)]
impl Drop for TimerResolution {
    fn drop(&mut self) {
        unsafe { timeEndPeriod(1) };
    }
}

struct Apartment {
    initialized: bool,
    _thread: PhantomData<Rc<()>>,
}
impl Apartment {
    fn enter() -> Result<Self> {
        let status = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if status != RPC_E_CHANGED_MODE {
            status.ok()?;
        }
        Ok(Self {
            initialized: status != RPC_E_CHANGED_MODE,
            _thread: PhantomData,
        })
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { CoUninitialize() }
        }
    }
}
#[derive(Clone, Copy, Debug, Serialize)]
pub enum Direction {
    Microphone,
    Playback,
}
impl Direction {
    fn flow(self) -> EDataFlow {
        match self {
            Self::Microphone => eCapture,
            Self::Playback => eRender,
        }
    }
}
#[derive(Serialize)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub direction: Direction,
    pub communications_default: bool,
}
fn enumerator() -> Result<IMMDeviceEnumerator> {
    Ok(unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }?)
}
fn owned_string(raw: PWSTR) -> Result<String> {
    let value = unsafe { raw.to_string() };
    unsafe { CoTaskMemFree(Some(raw.0.cast())) }
    Ok(value?)
}
pub fn devices() -> Result<Vec<DeviceInfo>> {
    let _apt = Apartment::enter()?;
    let en = enumerator()?;
    let mut all = Vec::new();
    for dir in [Direction::Microphone, Direction::Playback] {
        let default = unsafe { en.GetDefaultAudioEndpoint(dir.flow(), eCommunications) }
            .ok()
            .and_then(|d| unsafe { d.GetId() }.ok())
            .and_then(|s| owned_string(s).ok());
        let list = unsafe { en.EnumAudioEndpoints(dir.flow(), DEVICE_STATE_ACTIVE) }?;
        for i in 0..unsafe { list.GetCount() }? {
            let device = unsafe { list.Item(i) }?;
            let id = owned_string(unsafe { device.GetId() }?)?;
            let name = (|| -> Result<String> {
                unsafe {
                    let mut prop = device
                        .OpenPropertyStore(STGM_READ)?
                        .GetValue(&FRIENDLY_NAME)?;
                    let raw = PropVariantToStringAlloc(&prop);
                    let _ = PropVariantClear(&mut prop);
                    owned_string(raw?)
                }
            })()
            .unwrap_or_else(|_| id.clone());
            all.push(DeviceInfo {
                communications_default: Some(&id) == default.as_ref(),
                direction: dir,
                id,
                name,
            });
        }
    }
    Ok(all)
}

fn endpoint(dir: Direction, id: Option<&str>) -> Result<IMMDevice> {
    let en = enumerator()?;
    let device = match id {
        Some(id) => {
            ensure!(!id.is_empty() && !id.contains('\0'), "invalid endpoint ID");
            unsafe { en.GetDevice(&HSTRING::from(id)) }?
        }
        None => unsafe { en.GetDefaultAudioEndpoint(dir.flow(), eCommunications) }?,
    };
    ensure!(
        unsafe { device.cast::<IMMEndpoint>()?.GetDataFlow() }? == dir.flow(),
        "wrong audio endpoint direction"
    );
    Ok(device)
}
struct Stream {
    client: IAudioClient,
    _apt: Apartment,
    #[cfg(windows)]
    _timer: Option<TimerResolution>,
}
impl Stream {
    fn open(dir: Direction, id: Option<&str>, communications: bool) -> Result<Self> {
        let apt = Apartment::enter()?;
        let endpoint = endpoint(dir, id)?;
        let client: IAudioClient = unsafe { endpoint.Activate(CLSCTX_ALL, None) }?;
        let channels = match dir {
            Direction::Microphone => 1,
            Direction::Playback => 2,
        };
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: channels,
            nSamplesPerSec: 48000,
            nAvgBytesPerSec: 48000 * 2 * u32::from(channels),
            nBlockAlign: channels * 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let props = AudioClientProperties {
            cbSize: std::mem::size_of::<AudioClientProperties>() as u32,
            eCategory: if communications {
                AudioCategory_Communications
            } else {
                AudioCategory_Media
            },
            ..Default::default()
        };
        unsafe {
            client
                .cast::<IAudioClient2>()?
                .SetClientProperties(&props)?;
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                200_000,
                0,
                &format,
                None,
            )?;
        }
        Ok(Self {
            client,
            _apt: apt,
            #[cfg(windows)]
            _timer: TimerResolution::one_millisecond(),
        })
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

pub struct Microphone {
    capture: IAudioCaptureClient,
    _stream: Stream,
    aec_active: bool,
}
pub struct MicrophonePacket {
    pub first_frame: u64,
    pub samples: Vec<i16>,
    pub qpc_100ns: Option<u64>,
    pub discontinuity: bool,
}
impl Microphone {
    /// Enable Windows communications AEC when requested and supported by the endpoint.
    /// If the device exposes no controllable AEC effect, fall back cleanly to raw capture
    /// so the microphone remains usable and report `echo_cancellation_active() == false`.
    pub fn open(
        device_id: Option<&str>,
        echo_cancellation: bool,
        render_id: Option<&str>,
    ) -> Result<Self> {
        if echo_cancellation
            && let Ok(stream) = Self::open_with_aec(device_id, render_id)
        {
            return Ok(stream);
        }
        let stream = Stream::open(Direction::Microphone, device_id, false)?;
        let capture = unsafe { stream.client.GetService() }?;
        unsafe { stream.client.Start() }?;
        Ok(Self {
            capture,
            _stream: stream,
            aec_active: false,
        })
    }

    fn open_with_aec(device_id: Option<&str>, render_id: Option<&str>) -> Result<Self> {
        let stream = Stream::open(Direction::Microphone, device_id, true)?;
        let manager: IAudioEffectsManager = unsafe { stream.client.GetService() }
            .context("microphone exposes no controllable audio effects")?;
        let effect =
            aec(&manager)?.context("microphone does not offer acoustic echo cancellation")?;
        if effect.state != AUDIO_EFFECT_STATE_ON {
            ensure!(
                effect.canSetState.as_bool(),
                "microphone echo cancellation cannot be enabled"
            );
            unsafe { manager.SetAudioEffectState(AEC, AUDIO_EFFECT_STATE_ON) }?;
        }
        if let Some(id) = render_id {
            let selected = endpoint(Direction::Playback, Some(id))?;
            let render_id = owned_string(unsafe { selected.GetId() }?)?;
            let control: IAcousticEchoCancellationControl =
                unsafe { stream.client.GetService() }
                    .context("cannot select echo reference on this device")?;
            unsafe { control.SetEchoCancellationRenderEndpoint(&HSTRING::from(render_id)) }?;
        }
        ensure!(
            aec(&manager)?.is_some_and(|e| e.state == AUDIO_EFFECT_STATE_ON),
            "echo cancellation did not activate"
        );
        let capture = unsafe { stream.client.GetService() }?;
        unsafe { stream.client.Start() }?;
        Ok(Self {
            capture,
            _stream: stream,
            aec_active: true,
        })
    }

    pub fn echo_cancellation_active(&self) -> bool {
        self.aec_active
    }
    pub fn read(&mut self) -> Result<Option<MicrophonePacket>> {
        unsafe {
            if self.capture.GetNextPacketSize()? == 0 {
                return Ok(None);
            }
            let (mut ptr, mut frames, mut flags, mut stamp, mut first_frame) =
                (std::ptr::null_mut(), 0, 0, 0, 0);
            self.capture.GetBuffer(
                &mut ptr,
                &mut frames,
                &mut flags,
                Some(&mut first_frame),
                Some(&mut stamp),
            )?;
            let mut samples = vec![0i16; frames as usize];
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 == 0 && frames > 0 {
                if ptr.is_null() {
                    self.capture.ReleaseBuffer(frames)?;
                    anyhow::bail!("missing microphone packet")
                }
                std::ptr::copy_nonoverlapping(ptr, samples.as_mut_ptr().cast(), samples.len() * 2);
            }
            self.capture.ReleaseBuffer(frames)?;
            Ok(Some(MicrophonePacket {
                first_frame,
                samples,
                qpc_100ns: (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0)
                    .then_some(stamp),
                discontinuity: flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0,
            }))
        }
    }
}
fn aec(manager: &IAudioEffectsManager) -> Result<Option<AUDIO_EFFECT>> {
    let (mut ptr, mut len) = (std::ptr::null_mut(), 0);
    unsafe {
        manager.GetAudioEffects(&mut ptr, &mut len)?;
        if ptr.is_null() {
            ensure!(len == 0, "invalid effect list");
            return Ok(None);
        }
        let found = std::slice::from_raw_parts(ptr, len as usize)
            .iter()
            .find(|e| e.id == AEC)
            .copied();
        CoTaskMemFree(Some(ptr.cast()));
        Ok(found)
    }
}

pub struct Playback {
    render: IAudioRenderClient,
    stream: Stream,
    capacity: u32,
    started: bool,
}
impl Playback {
    pub fn open(device_id: Option<&str>) -> Result<Self> {
        let stream = Stream::open(Direction::Playback, device_id, false)?;
        let capacity = unsafe { stream.client.GetBufferSize() }?;
        let render = unsafe { stream.client.GetService() }?;
        Ok(Self {
            render,
            stream,
            capacity,
            started: false,
        })
    }
    /// Number of frames needed to return to the requested padding, within the endpoint capacity.
    pub fn frames_to_fill(&self, target_padding: usize) -> Result<usize> {
        let padding = unsafe { self.stream.client.GetCurrentPadding() }? as usize;
        Ok(target_padding
            .min(self.capacity as usize)
            .saturating_sub(padding))
    }

    /// Write up to the available endpoint space, returning the number of stereo frames accepted.
    pub fn write(&mut self, interleaved: &[i16]) -> Result<usize> {
        ensure!(
            interleaved.len().is_multiple_of(2),
            "incomplete stereo frame"
        );
        let count = self
            .frames_to_fill(self.capacity as usize)?
            .min(interleaved.len() / 2);
        if count == 0 {
            return Ok(0);
        }
        unsafe {
            let dest = self.render.GetBuffer(count as u32)?;
            if dest.is_null() {
                self.render.ReleaseBuffer(0, 0)?;
                anyhow::bail!("missing render buffer")
            }
            std::ptr::copy_nonoverlapping(interleaved.as_ptr().cast(), dest, count * 4);
            self.render.ReleaseBuffer(count as u32, 0)?;
            if !self.started {
                self.stream.client.Start()?;
                self.started = true;
            }
            Ok(count)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires a real Windows output endpoint; writes silence only"]
    fn render_synthetic_silence_without_opening_a_microphone() -> Result<()> {
        let mut output = Playback::open(None)?;
        let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut frames = 0;
        while frames < 4800 && std::time::Instant::now() < until {
            frames += output.write(&[0; 960])?;
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        ensure!(
            frames >= 4800,
            "audio endpoint did not consume 100 ms of silence"
        );
        Ok(())
    }
}
