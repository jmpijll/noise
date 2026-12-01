//! User-selected Windows window/display capture. The HWND passed to the picker
//! identifies the owning application window; Windows chooses the source.
use std::{
    future::Future,
    marker::PhantomData,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, sync_channel},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Graphics::{
        Capture::{
            Direct3D11CaptureFrame, Direct3D11CaptureFramePool as FramePool, GraphicsCaptureItem,
            GraphicsCapturePicker, GraphicsCaptureSession,
        },
        DirectX::Direct3D11::IDirect3DDevice,
        SizeInt32,
    },
    Win32::{
        Foundation::HWND,
        Graphics::{
            Direct3D11::{ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D},
            Dxgi::IDXGIDevice,
        },
        System::{
            Threading::GetCurrentThreadId,
            WinRT::Direct3D11::{
                CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
            },
        },
        UI::{
            Shell::IInitializeWithWindow,
            WindowsAndMessaging::{
                DispatchMessageW, GetWindowThreadProcessId, MSG, PM_REMOVE, PeekMessageW,
                PostQuitMessage, TranslateMessage, WM_QUIT,
            },
        },
    },
    core::{IInspectable, Interface},
};

use super::{
    SourcePixels,
    pool::{Apartment, create_device},
};

/// Only the Windows picker can supply a source to application code.
#[derive(Clone)]
pub struct SelectedSource(GraphicsCaptureItem);

impl SelectedSource {
    /// Call from the WinRT-initialized UI thread owning `owner` on a Share
    /// gesture. Continue pumping UI messages while awaiting the selection.
    /// Dismissing the picker returns `None` and starts no capture session.
    pub fn pick(owner: HWND) -> Result<impl Future<Output = Result<Option<Self>>>> {
        ensure!(
            !owner.is_invalid()
                && unsafe { GetWindowThreadProcessId(owner, None) == GetCurrentThreadId() },
            "the picker must be opened by its owner window's UI thread"
        );
        ensure!(
            GraphicsCaptureSession::IsSupported()?,
            "Windows Graphics Capture unavailable"
        );
        let picker = GraphicsCapturePicker::new()?;
        unsafe { picker.cast::<IInitializeWithWindow>()?.Initialize(owner)? };
        let operation = picker.PickSingleItemAsync()?;
        Ok(async move {
            let result = operation.await;
            drop(picker);
            match result {
                Ok(item) => Ok(Some(Self(item))),
                // windows-core projects a successful null interface as Error::empty().
                Err(e) if e.code().is_ok() || e.code() == windows::Win32::Foundation::E_ABORT => {
                    Ok(None)
                }
                Err(e) => Err(e.into()),
            }
        })
    }

    pub fn display_name(&self) -> Result<String> {
        Ok(self.0.DisplayName()?.to_string_lossy())
    }

    pub fn size(&self) -> Result<(u32, u32)> {
        dimensions(self.0.Size()?)
    }

    #[cfg(all(test, feature = "native-nvidia"))]
    pub(super) fn from_fixture(window: &super::generated::GeneratedWindow) -> Result<Self> {
        use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
        let factory = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        Ok(Self(unsafe { factory.CreateForWindow(window.hwnd())? }))
    }

    /// Start the selected item on a capture worker. The OS capture border
    /// remains enabled. The API returns BGRA8 SDR surfaces.
    pub fn start(self, fps: u32) -> Result<SelectedCapture> {
        self.start_with(fps, SourcePixels::Bgra8)
    }

    /// Preserve Windows linear extended-range colour in an FP16 frame pool.
    /// Encoding these frames produces limited-range, 10-bit BT.2020 PQ AV1.
    pub fn start_hdr(self, fps: u32) -> Result<SelectedCapture> {
        self.start_with(fps, SourcePixels::ScRgb16)
    }

    fn start_with(self, fps: u32, pixels: SourcePixels) -> Result<SelectedCapture> {
        ensure!((1..=240).contains(&fps), "unsupported capture rate");
        let apartment = Apartment::enter()?;
        let item = self.0;
        let size = item.Size()?;
        dimensions(size)?;
        let (device, context) = create_device()?;
        let dxgi: IDXGIDevice = device.cast()?;
        let winrt_device: IDirect3DDevice =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
        let pool = FramePool::CreateFreeThreaded(&winrt_device, pixels.winrt(), BUFFERS, size)?;
        let session = pool.CreateCaptureSession(&item)?;
        // Optional on older Windows. The OS chooses the available cadence.
        let _ = session.SetMinUpdateInterval(TimeSpan {
            Duration: 10_000_000 / i64::from(fps),
        });
        let (notify, wake) = sync_channel(1);
        let closed = Arc::new(AtomicBool::new(false));
        let mut capture = SelectedCapture {
            item,
            session,
            pool,
            winrt_device,
            pixels,
            device,
            context,
            size,
            wake,
            closed: closed.clone(),
            arrived_token: None,
            closed_token: None,
            _thread: PhantomData,
            _apartment: apartment,
        };
        let notify_frame = notify.clone();
        capture.arrived_token = Some(capture.pool.FrameArrived(&TypedEventHandler::<
            FramePool,
            IInspectable,
        >::new(move |_, _| {
            let _ = notify_frame.try_send(());
            Ok(())
        }))?);
        capture.closed_token = Some(capture.item.Closed(&TypedEventHandler::<
            GraphicsCaptureItem,
            IInspectable,
        >::new(move |_, _| {
            closed.store(true, Ordering::Release);
            let _ = notify.try_send(());
            Ok(())
        }))?);
        capture.session.StartCapture()?;
        Ok(capture)
    }
}

const BUFFERS: i32 = 2;

fn dimensions(size: SizeInt32) -> Result<(u32, u32)> {
    ensure!(
        (1..=16384).contains(&size.Width) && (1..=16384).contains(&size.Height),
        "unsupported capture dimensions {}x{}",
        size.Width,
        size.Height
    );
    Ok((size.Width as u32, size.Height as u32))
}

pub struct SelectedCapture {
    item: GraphicsCaptureItem,
    session: GraphicsCaptureSession,
    pool: FramePool,
    winrt_device: IDirect3DDevice,
    pixels: SourcePixels,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    size: SizeInt32,
    wake: Receiver<()>,
    closed: Arc<AtomicBool>,
    arrived_token: Option<i64>,
    closed_token: Option<i64>,
    _thread: PhantomData<Rc<()>>,
    _apartment: Apartment,
}

pub enum CaptureEvent<'a> {
    Frame(SelectedFrame<'a>),
    Resized(u32, u32),
    Timeout,
    Closed,
}

/// Valid BGRA8 or FP16 content is the top-left rectangle of the D3D texture of
/// `size`. All consumers must finish their copy before releasing the frame.
pub struct SelectedFrame<'a> {
    frame: Direct3D11CaptureFrame,
    texture: ID3D11Texture2D,
    pub size: (u32, u32),
    pub system_relative_100ns: i64,
    _capture: PhantomData<&'a mut SelectedCapture>,
}

impl SelectedFrame<'_> {
    pub fn texture(&self) -> &ID3D11Texture2D {
        &self.texture
    }
}

impl Drop for SelectedFrame<'_> {
    fn drop(&mut self) {
        let _ = self.frame.Close();
    }
}

// WGC may post messages to hidden windows on its capture thread, including
// the source-closed notification. Service them even when the source is idle.
fn pump_messages() -> bool {
    let mut message = MSG::default();
    unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            if message.message == WM_QUIT {
                PostQuitMessage(message.wParam.0 as i32);
                return false;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    true
}

impl SelectedCapture {
    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }
    pub fn context(&self) -> &ID3D11DeviceContext {
        &self.context
    }
    pub fn size(&self) -> (u32, u32) {
        (self.size.Width as u32, self.size.Height as u32)
    }

    /// On resize the frame pool is recreated before exposing any new content.
    /// Reconfigure the downstream encoder when receiving `Resized`.
    pub fn next_frame(&mut self, timeout: Duration) -> Result<CaptureEvent<'_>> {
        let start = Instant::now();
        loop {
            if !pump_messages() || self.closed.load(Ordering::Acquire) {
                return Ok(CaptureEvent::Closed);
            }
            match self.pool.TryGetNextFrame() {
                Ok(frame) => {
                    let size = frame.ContentSize()?;
                    if size.Width > 0 && size.Height > 0 {
                        let (w, h) = dimensions(size)?;
                        if size != self.size {
                            frame.Close()?;
                            self.pool.Recreate(
                                &self.winrt_device,
                                self.pixels.winrt(),
                                BUFFERS,
                                size,
                            )?;
                            self.size = size;
                            return Ok(CaptureEvent::Resized(w, h));
                        }
                        let timestamp = frame.SystemRelativeTime()?.Duration;
                        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
                        let texture = unsafe { access.GetInterface()? };
                        return Ok(CaptureEvent::Frame(SelectedFrame {
                            frame,
                            texture,
                            size: (w, h),
                            system_relative_100ns: timestamp,
                            _capture: PhantomData,
                        }));
                    }
                    frame.Close()?;
                }
                Err(e) if e.code().is_ok() => {}
                Err(_) if self.closed.load(Ordering::Acquire) => return Ok(CaptureEvent::Closed),
                Err(e) => return Err(e).context("reading the selected capture frame"),
            }
            match self.wake.recv_timeout(
                timeout
                    .saturating_sub(start.elapsed())
                    .min(Duration::from_millis(16)),
            ) {
                Ok(()) => {}
                Err(RecvTimeoutError::Timeout) if start.elapsed() >= timeout => {
                    return Ok(CaptureEvent::Timeout);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => bail!("capture notification channel closed"),
            }
        }
    }

    #[cfg(feature = "native-nvidia")]
    pub fn encoder_size(&self) -> Result<(u32, u32)> {
        super::resize::fitted_size(self.size())
    }

    #[cfg(feature = "native-nvidia")]
    pub fn encoder(
        &self,
        config: crate::native_video::encoder::EncoderConfig,
    ) -> Result<SelectedEncoder> {
        let (w, h) = self.size();
        ensure!(
            (config.width, config.height) == self.encoder_size()?,
            "encoder must match the fitted capture rectangle"
        );
        Ok(SelectedEncoder {
            size: (w, h),
            retained: super::resize::Retained::new(
                &self.device,
                &self.context,
                (w, h),
                self.pixels,
            )?,
            inner: super::CaptureEncoder::new(&self.device, &self.context, config, self.pixels)?,
        })
    }
}

impl Drop for SelectedCapture {
    fn drop(&mut self) {
        if let Some(token) = self.closed_token {
            let _ = self.item.RemoveClosed(token);
        }
        if let Some(token) = self.arrived_token {
            let _ = self.pool.RemoveFrameArrived(token);
        }
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

#[cfg(feature = "native-nvidia")]
pub struct SelectedEncoder {
    size: (u32, u32),
    retained: super::resize::Retained,
    inner: super::CaptureEncoder,
}

#[cfg(feature = "native-nvidia")]
impl SelectedEncoder {
    pub fn backend(&self) -> &crate::native_video::encoder::Encoder {
        self.inner.encoder()
    }
    pub(super) fn retain_frame(&mut self, frame: &SelectedFrame<'_>) -> Result<()> {
        ensure!(self.size == frame.size, "selected window was resized");
        self.retained.update(frame.texture())
    }
    pub(super) fn encode_cached(&mut self, force_keyframe: bool) -> Result<bytes::Bytes> {
        self.inner
            .encode_texture(&self.retained.texture, force_keyframe, None)
    }
    pub fn encode(
        &mut self,
        frame: &SelectedFrame<'_>,
        force_keyframe: bool,
    ) -> Result<bytes::Bytes> {
        ensure!(self.size == frame.size, "selected window was resized");
        if !self.retained.scales() {
            self.inner
                .encode_texture(&frame.texture, force_keyframe, None)
        } else {
            self.retain_frame(frame)?;
            self.encode_cached(force_keyframe)
        }
    }
    pub fn set_bitrate(&mut self, kbps: u32) -> Result<()> {
        self.inner.set_bitrate(kbps)
    }
    pub fn last_keyframe(&self) -> bool {
        self.inner.encoder().last_keyframe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_owner_cannot_open_picker() {
        assert!(SelectedSource::pick(HWND::default()).is_err());
    }

    #[cfg(feature = "native-nvidia")]
    #[test]
    #[ignore = "requires an interactive Windows GPU session with AV1 NVENC/NVDEC"]
    fn selected_capture_encodes_generated_window_through_to_pixels() -> Result<()> {
        use crate::native_video::{
            decoder::{Decoder, LumaReadback},
            encoder::EncoderConfig,
        };
        let _com = Apartment::enter()?;
        let mut source = super::super::generated::GeneratedWindow::new(1, 640, 360)?;
        // Only this test can construct a selected item outside the OS picker.
        // The handle comes from the synthetic window created immediately above.
        let mut capture = SelectedSource::from_fixture(&source)?.start(30)?;
        assert_eq!(capture.size(), (640, 360));
        let mut encoder = capture.encoder(EncoderConfig {
            width: 640,
            height: 360,
            fps: 30,
            kbps: 2_500,
            gop: 30,
        })?;
        let mut decoder = Decoder::new(
            (640, 360),
            LumaReadback {
                output: (640, 360),
                region: (512, 16),
            },
        )?;
        let mut ids = std::collections::BTreeSet::new();
        let mut encoded = 0;
        source.start(Instant::now() + Duration::from_millis(100), 30, 60)?;
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until && ids.len() < 5 {
            if let CaptureEvent::Frame(frame) = capture.next_frame(Duration::from_millis(150))? {
                let payload = encoder.encode(&frame, encoded == 0)?;
                if encoded == 0 {
                    assert!(encoder.last_keyframe());
                }
                encoded += 1;
                for picture in decoder.decode(&payload, frame.system_relative_100ns)? {
                    let levels = std::array::from_fn(|n| picture.luma[8 * 512 + 16 * n + 8]);
                    if let Some((1, id)) = super::super::checked_marker(&levels) {
                        ids.insert(id);
                    }
                }
            }
        }
        assert!(
            ids.len() >= 5,
            "expected 5 distinct source IDs through selected capture, got {ids:?}"
        );
        use windows::Win32::UI::WindowsAndMessaging::{
            SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos,
        };
        unsafe {
            SetWindowPos(
                source.hwnd(),
                None,
                0,
                0,
                642,
                362,
                SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER,
            )?
        };
        let until = Instant::now() + Duration::from_secs(3);
        while capture.size() == (640, 360) && Instant::now() < until {
            let _ = capture.next_frame(Duration::from_millis(100))?;
        }
        assert_ne!(capture.size(), (640, 360));
        assert_eq!(capture.size(), dimensions(capture.item.Size()?)?);
        source.end()?;
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until {
            if matches!(
                capture.next_frame(Duration::from_millis(100))?,
                CaptureEvent::Closed
            ) {
                return Ok(());
            }
        }
        bail!("selected item did not close after its generated source closed")
    }
}
