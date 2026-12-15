//! Low-delay AV1, VP8, H.264, H.265 and VP9 decoding with NVDEC. The parser
//! invokes its callbacks synchronously on the decode thread. Only the requested
//! luma crop crosses from the GPU to host memory.
//!
//! AV1 and VP8 surfaces are allocated from the declared dimensions before any
//! bitstream arrives. H.264, H.265 and VP9 code a padded picture whose size is
//! only known from the sequence itself, so their surfaces are allocated in the
//! first sequence callback, after that sequence has confirmed the declaration.
//!
//! `Device::open_hdr` opts into 10-bit BT.2020 PQ streams instead: frames are
//! decoded to P016 at full resolution and only `HdrSamples` are read back
//! (see `decoder/hdr.rs`). The 8-bit path creates no HDR resources.

pub mod hdr;
pub use hdr::{HdrOutput, HdrSamples};
#[cfg(feature = "windows-capture")]
pub mod presentation;
#[cfg(feature = "windows-capture")]
pub use presentation::{
    PresentEvent, PresentationColor, PresentationConfig, PresentationDevice, PresentationReport,
    PresentationSink, Slot, SlotReport, SurfaceTap, TimingStats,
};

use super::cuda::{Primary, check};
use crate::rtc::media;
use anyhow::{Context, Result, anyhow, bail, ensure};
use mini_cuda::{CUstream, DriverApi};
use mini_nvcodec::{CuvidApi, cuvid_sys as nv};
use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
};

#[derive(Clone, Copy)]
pub struct LumaReadback {
    pub output: (u32, u32),
    /// Top-left rectangle of the scaled surface to return.
    pub region: (u32, u32),
}

pub struct Picture {
    pub timestamp: i64,
    /// The requested 8-bit luma crop; empty for an HDR decoder.
    pub luma: Vec<u8>,
    /// Samples from an HDR decoder; `None` for the 8-bit path.
    pub hdr: Option<HdrSamples>,
    /// Optional stratified 8-bit NV12 samples from this full-resolution picture.
    #[cfg(feature = "windows-capture")]
    pub quality: Option<Vec<u8>>,
}

#[derive(Clone, Copy)]
enum Output {
    Luma(LumaReadback),
    Hdr(HdrOutput),
    #[cfg(feature = "windows-capture")]
    Presented {
        luma_marker_readback: bool,
    },
}

struct State {
    nv: &'static CuvidApi,
    cuda: &'static DriverApi,
    decoder: nv::CUvideodecoder,
    stream: CUstream,
    /// Declared visible size; each sequence must confirm it.
    coded: (u32, u32),
    /// Size of the mapped output surface.
    target: (u32, u32),
    /// Fixed presentation canvas the visible picture is fitted into.
    canvas: Option<(u32, u32)>,
    /// Padded size of the surfaces `decoder` was created with.
    allocated: Option<(u32, u32)>,
    /// Decode surfaces owned by `decoder` and announced to the parser.
    surfaces: u32,
    codec: nv::cudaVideoCodec,
    output: Output,
    /// Kernel module and buffers, present only for an HDR decoder.
    gpu: Option<hdr::Gpu>,
    /// Presentation staging tap for a presented SDR or HDR decoder.
    #[cfg(feature = "windows-capture")]
    tap: Option<SurfaceTap>,
    #[cfg(feature = "windows-capture")]
    quality_fps: Option<u32>,
    #[cfg(feature = "windows-capture")]
    quality_first: bool,
    pictures: Vec<Picture>,
    error: Option<anyhow::Error>,
    staging: Vec<u8>,
    /// A sequence header has confirmed the declared format.
    sequenced: bool,
    /// End of stream was submitted; a null display picture is the EOS notice.
    ending: bool,
    /// The parser is being destroyed; late callbacks must not touch the GPU.
    closing: bool,
}

// These callbacks never unwind into the driver. A reported callback failure
// is sticky because some driver versions still return success from Parse.
unsafe fn callback(user: *mut c_void, op: impl FnOnce(&mut State) -> Result<i32>) -> i32 {
    if user.is_null() {
        return 0;
    }
    // pUserData is the Box::into_raw pointer owned by Decoder. It is freed only
    // after the parser is destroyed, and no other reference to State is live
    // while cuvidParseVideoData runs.
    let state = unsafe { &mut *user.cast::<State>() };
    if state.error.is_some() || state.closing {
        return 0;
    }
    match catch_unwind(AssertUnwindSafe(|| op(state))) {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => {
            state.error = Some(error);
            0
        }
        Err(_) => {
            state.error = Some(anyhow!("panic in NVDEC parser callback"));
            0
        }
    }
}

const DECODE_SURFACES: u32 = 12;
/// Hard driver limit on the surfaces one decoder can register.
const MAX_DECODE_SURFACES: u32 = nv::MAX_NUM_REGISTERED_DECODE_SURFACES as u32;
/// Largest coding block of any supported codec: the most padding a coded
/// picture can carry beyond its visible area on either axis.
const MAX_CODED_PADDING: u32 = 64;

/// These codecs pad the coded picture to whole blocks and report the padded
/// size only in their sequence, so their decoder is created from that sequence.
fn sized_by_sequence(codec: nv::cudaVideoCodec) -> bool {
    codec == nv::cudaVideoCodec::H264
        || codec == nv::cudaVideoCodec::HEVC
        || codec == nv::cudaVideoCodec::VP9
}

fn nv_codec(codec: media::Codec) -> Result<nv::cudaVideoCodec> {
    Ok(match codec {
        media::Codec::Av1 => nv::cudaVideoCodec::AV1,
        media::Codec::Vp8 => nv::cudaVideoCodec::VP8,
        media::Codec::H264 => nv::cudaVideoCodec::H264,
        media::Codec::H265 => nv::cudaVideoCodec::HEVC,
        media::Codec::Vp9 => nv::cudaVideoCodec::VP9,
        media::Codec::Opus => bail!("opus is not a video codec"),
    })
}

/// The sequence must match the surfaces created from the declared dimensions,
/// including the visible area: a cropped stream would otherwise be scaled with
/// a different geometry than the marker strip expects.
fn validate_format(
    format: &nv::CUVIDEOFORMAT,
    coded: (u32, u32),
    codec: nv::cudaVideoCodec,
    pq: bool,
) -> Result<()> {
    ensure!(
        format.codec == codec
            && format.chroma_format == nv::cudaVideoChromaFormat::YUV420
            && format.progressive_sequence != 0,
        "expected progressive 4:2:0 {codec:?}"
    );
    if pq {
        hdr::validate_signal(format)?;
    } else {
        ensure!(
            format.bit_depth_luma_minus8 == 0 && format.bit_depth_chroma_minus8 == 0,
            "expected 8-bit {codec:?}"
        );
    }
    let allowed_extent = |actual: u32, visible: u32| {
        actual == visible
            || (codec == nv::cudaVideoCodec::VP8 && actual == visible.next_multiple_of(16))
            || (sized_by_sequence(codec)
                && actual > visible
                && actual - visible < MAX_CODED_PADDING)
    };
    ensure!(
        allowed_extent(format.coded_width, coded.0) && allowed_extent(format.coded_height, coded.1),
        "coded dimensions {}x{} differ from the declared {}x{}",
        format.coded_width,
        format.coded_height,
        coded.0,
        coded.1
    );
    let area = format.display_area;
    let full = nv::CUVIDEOFORMAT_display_area {
        left: 0,
        top: 0,
        right: i32::try_from(coded.0)?,
        bottom: i32::try_from(coded.1)?,
    };
    ensure!(
        area == full,
        "visible area ({},{})-({},{}) differs from the declared {}x{} frame",
        area.left,
        area.top,
        area.right,
        area.bottom,
        coded.0,
        coded.1
    );
    let limit = if sized_by_sequence(codec) {
        MAX_DECODE_SURFACES
    } else {
        DECODE_SURFACES
    };
    ensure!(
        u32::from(format.min_num_decode_surfaces) <= limit,
        "stream requires more decode surfaces"
    );
    Ok(())
}

unsafe extern "C" fn sequence(user: *mut c_void, format: *mut nv::CUVIDEOFORMAT) -> i32 {
    unsafe {
        callback(user, |state| {
            let format = format.as_ref().context("missing NVDEC sequence format")?;
            let pq = matches!(state.output, Output::Hdr(_));
            validate_format(format, state.coded, state.codec, pq)?;
            if sized_by_sequence(state.codec) {
                let allocated = (format.coded_width, format.coded_height);
                match state.allocated {
                    // A later sequence may repeat the format, never change it:
                    // a new size needs a new declaration and a new decoder.
                    Some(existing) => ensure!(
                        existing == allocated,
                        "coded dimensions changed to {}x{} inside one declared format",
                        allocated.0,
                        allocated.1
                    ),
                    None => {
                        // The declared size passed this check at creation;
                        // the padded size must fit the hardware as well.
                        check_caps(state.nv, allocated, state.codec, pq)?;
                        let surfaces =
                            u32::from(format.min_num_decode_surfaces).max(DECODE_SURFACES);
                        state.create_decoder(allocated, surfaces)?;
                    }
                }
            }
            state.sequenced = true;
            Ok(state.surfaces as i32)
        })
    }
}

unsafe extern "C" fn decode_picture(user: *mut c_void, params: *mut nv::CUVIDPICPARAMS) -> i32 {
    unsafe {
        callback(user, |state| {
            ensure!(!params.is_null(), "missing NVDEC picture");
            ensure!(
                state.sequenced && !state.decoder.is_null(),
                "NVDEC picture before a sequence header"
            );
            check(
                (state.nv.cuvidDecodePicture)(state.decoder, params),
                "cuvidDecodePicture",
            )?;
            Ok(1)
        })
    }
}

unsafe extern "C" fn display(user: *mut c_void, info: *mut nv::CUVIDPARSERDISPINFO) -> i32 {
    unsafe {
        callback(user, |state| {
            let Some(info) = info.as_ref() else {
                ensure!(state.ending, "missing NVDEC display picture");
                return Ok(1);
            };
            ensure!(state.sequenced, "NVDEC display before a sequence header");
            state.observe(info)?;
            Ok(1)
        })
    }
}

/// Keep the first `width` bytes of each pitched row.
fn crop_rows(staging: &[u8], pitch: usize, width: usize, height: usize) -> Vec<u8> {
    let mut luma = Vec::with_capacity(width * height);
    for row in staging.chunks(pitch).take(height) {
        luma.extend_from_slice(&row[..width]);
    }
    luma
}

/// Sample the top-left 512x16 reference marker strip from a full-resolution
/// pitched 8-bit luma plane so callers can keep per-track decoder observation
/// alongside post-render DXGI backbuffer marker verification.
#[cfg(feature = "windows-capture")]
fn sample_marker_patch_nearest(
    staging: &[u8],
    pitch: usize,
    coded_w: usize,
    coded_h: usize,
) -> Vec<u8> {
    const PATCH_W: usize = 512;
    const PATCH_H: usize = 16;
    let mut luma = Vec::with_capacity(PATCH_W * PATCH_H);
    for py in 0..PATCH_H {
        let sy = (py * coded_h) / 360;
        let row = &staging[sy * pitch..];
        for px in 0..PATCH_W {
            let sx = (px * coded_w) / 640;
            luma.push(row[sx]);
        }
    }
    luma
}

impl State {
    /// Create the hardware decoder for surfaces of `allocated` pixels showing
    /// the declared visible area. Requires the CUDA context to be current.
    fn create_decoder(&mut self, allocated: (u32, u32), surfaces: u32) -> Result<()> {
        ensure!(self.decoder.is_null(), "NVDEC decoder already exists");
        let pq = matches!(self.output, Output::Hdr(_));
        // Plain C data: pointers, integers and transparent integer wrappers.
        // Zero the reserved fields before the driver reads them.
        let mut config: nv::CUVIDDECODECREATEINFO = unsafe { std::mem::zeroed() };
        config.CodecType = self.codec;
        config.ChromaFormat = nv::cudaVideoChromaFormat::YUV420;
        config.ulWidth = allocated.0;
        config.ulHeight = allocated.1;
        config.ulMaxWidth = allocated.0;
        config.ulMaxHeight = allocated.1;
        if allocated != self.coded {
            // Only the declared picture is scaled to the output; the block
            // padding below and to the right of it never reaches a surface.
            config.display_area = nv::CUVIDRECT {
                left: 0,
                top: 0,
                right: i16::try_from(self.coded.0)?,
                bottom: i16::try_from(self.coded.1)?,
            };
        }
        config.ulTargetWidth = self.target.0;
        config.ulTargetHeight = self.target.1;
        if let Some(canvas) = self.canvas {
            config.target_rect = fitted_rect(self.coded, canvas);
        }
        if pq {
            config.bitDepthMinus8 = 2;
            config.OutputFormat = nv::cudaVideoSurfaceFormat::P016;
        }
        config.ulNumDecodeSurfaces = surfaces;
        config.ulNumOutputSurfaces = 2;
        config.ulCreationFlags = nv::cudaVideoCreate_PreferCUVID;
        let mut decoder = ptr::null_mut();
        check(
            unsafe { (self.nv.cuvidCreateDecoder)(&mut decoder, &mut config) },
            "cuvidCreateDecoder",
        )?;
        // Stored only after the call succeeded, so a failed create never
        // leaves an undefined handle behind.
        self.decoder = decoder;
        self.allocated = Some(allocated);
        self.surfaces = surfaces;
        Ok(())
    }

    fn observe(&mut self, info: &nv::CUVIDPARSERDISPINFO) -> Result<()> {
        ensure!(
            self.pictures.len() < self.surfaces as usize,
            "too many pictures from one packet"
        );
        // All reserved fields and optional pointers are zero as required by NVDEC.
        let mut params: nv::CUVIDPROCPARAMS = unsafe { std::mem::zeroed() };
        params.progressive_frame = 1;
        params.output_stream = self.stream;
        let (mut device_ptr, mut pitch) = (0, 0);
        check(
            unsafe {
                (self.nv.cuvidMapVideoFrame64)(
                    self.decoder,
                    info.picture_index,
                    &mut device_ptr,
                    &mut pitch,
                    &mut params,
                )
            },
            "cuvidMapVideoFrame64",
        )?;
        // Unmap on every path, including a failed copy or allocation.
        let mapped = Mapped {
            nv: self.nv,
            decoder: self.decoder,
            pointer: device_ptr,
        };
        let readback = match self.output {
            Output::Luma(readback) => readback,
            Output::Hdr(_) => {
                let samples = self
                    .gpu
                    .as_mut()
                    .map(|g| g.sample(self.stream, mapped.pointer, pitch))
                    .transpose()?;
                #[cfg(feature = "windows-capture")]
                if let Some(tap) = self.tap.as_mut() {
                    tap.submit_yuv420(
                        self.stream,
                        mapped.pointer,
                        pitch,
                        self.target.0,
                        self.target.1,
                        info.timestamp,
                    )?;
                }
                drop(mapped);
                self.pictures.push(Picture {
                    timestamp: info.timestamp,
                    luma: Vec::new(),
                    hdr: samples,
                    #[cfg(feature = "windows-capture")]
                    quality: None,
                });
                return Ok(());
            }
            #[cfg(feature = "windows-capture")]
            Output::Presented {
                luma_marker_readback,
            } => {
                let (coded_w, coded_h) = self.target;
                ensure!(
                    pitch >= coded_w && pitch <= 65536,
                    "invalid mapped NV12 surface pitch"
                );
                let tap = self.tap.as_mut().context("presentation tap missing")?;
                // Copy full-resolution NV12 into the slot's CUDA staging pool on `self.stream`
                // and synchronize `self.stream` BEFORE `mapped` drops (`cuvidUnmapVideoFrame64`).
                tap.submit_yuv420(
                    self.stream,
                    mapped.pointer,
                    pitch,
                    coded_w,
                    coded_h,
                    info.timestamp,
                )?;
                let luma = if luma_marker_readback {
                    let max_sy = (15 * coded_h as usize) / 360;
                    let max_sx = (511 * coded_w as usize) / 640;
                    let len = pitch as usize * max_sy + max_sx + 1;
                    self.staging.resize(len, 0);
                    // `submit_nv12` already synchronised `self.stream`, so the Y plane is ready.
                    unsafe {
                        check(
                            (self.cuda.cuMemcpyDtoH_v2)(
                                self.staging.as_mut_ptr().cast(),
                                mapped.pointer,
                                len,
                            ),
                            "cuMemcpyDtoH(presented marker strip)",
                        )?;
                    }
                    sample_marker_patch_nearest(
                        &self.staging,
                        pitch as usize,
                        coded_w as usize,
                        coded_h as usize,
                    )
                } else {
                    Vec::new()
                };
                let quality = if let Some(fps) = self.quality_fps {
                    let rtp = u32::try_from(info.timestamp)?;
                    let id = ((u64::from(rtp) * u64::from(fps) + 45_000) / 90_000) as u32;
                    if std::mem::take(&mut self.quality_first) || super::quality::due(id, fps) {
                        Some(unsafe {
                            super::quality::read(
                                self.cuda,
                                mapped.pointer,
                                pitch as usize,
                                self.target,
                                id,
                            )?
                        })
                    } else {
                        None
                    }
                } else {
                    None
                };
                drop(mapped);
                self.pictures.push(Picture {
                    timestamp: info.timestamp,
                    luma,
                    quality,
                    hdr: None,
                });
                return Ok(());
            }
        };
        let (w, h) = readback.region;
        ensure!(
            pitch >= readback.output.0 && pitch <= 65536,
            "invalid mapped surface pitch"
        );
        let len = pitch as usize * (h - 1) as usize + w as usize;
        self.staging.resize(len, 0);
        unsafe {
            check(
                (self.cuda.cuStreamSynchronize)(self.stream),
                "cuStreamSynchronize",
            )?;
            check(
                (self.cuda.cuMemcpyDtoH_v2)(self.staging.as_mut_ptr().cast(), mapped.pointer, len),
                "cuMemcpyDtoH",
            )?;
        }
        drop(mapped);
        let luma = crop_rows(&self.staging, pitch as usize, w as usize, h as usize);
        self.pictures.push(Picture {
            timestamp: info.timestamp,
            luma,
            hdr: None,
            #[cfg(feature = "windows-capture")]
            quality: None,
        });
        Ok(())
    }
}

struct Mapped {
    nv: &'static CuvidApi,
    decoder: nv::CUvideodecoder,
    pointer: u64,
}
impl Drop for Mapped {
    fn drop(&mut self) {
        unsafe {
            (self.nv.cuvidUnmapVideoFrame64)(self.decoder, self.pointer);
        }
    }
}

pub struct Decoder {
    primary: Primary,
    parser: nv::CUvideoparser,
    /// Owned allocation from `Box::into_raw`, shared with the parser callbacks.
    /// A raw pointer (not a Box) so moving Decoder never asserts uniqueness
    /// over memory the driver still references.
    state: *mut State,
    ended: bool,
}

/// Prepare the driver's primary context while an authenticated viewer joins.
/// Construction and subsequent decoder use stay on the same worker thread.
pub struct Device(Primary);

impl Device {
    pub fn prepare() -> Result<Self> {
        let primary = Primary::retain()?;
        mini_nvcodec::require_cuvid()?;
        Ok(Self(primary))
    }

    pub fn open(self, coded: (u32, u32), readback: LumaReadback) -> Result<Decoder> {
        Decoder::create(
            nv::cudaVideoCodec::AV1,
            coded,
            Output::Luma(readback),
            Some(self.0),
            #[cfg(feature = "windows-capture")]
            None,
        )
    }

    /// Decode SDR VP8 into an NV12 luma readback.
    pub fn open_vp8(self, coded: (u32, u32), readback: LumaReadback) -> Result<Decoder> {
        Decoder::create(
            nv::cudaVideoCodec::VP8,
            coded,
            Output::Luma(readback),
            Some(self.0),
            #[cfg(feature = "windows-capture")]
            None,
        )
    }

    /// Decode 8-bit SDR video of any playback codec into an NV12 luma readback.
    pub fn open_codec(
        self,
        codec: media::Codec,
        coded: (u32, u32),
        readback: LumaReadback,
    ) -> Result<Decoder> {
        Decoder::create(
            nv_codec(codec)?,
            coded,
            Output::Luma(readback),
            Some(self.0),
            #[cfg(feature = "windows-capture")]
            None,
        )
    }

    /// Decode a publication of any playback codec onto one presentation tile.
    /// The tile's colour mode selects the path: an SDR tile takes 8-bit video;
    /// a PQ or tone-mapped tile takes 10-bit BT.2020 PQ, which only AV1 and
    /// H.265 can signal.
    #[cfg(feature = "windows-capture")]
    pub fn open_playback(
        self,
        codec: media::Codec,
        coded: (u32, u32),
        tap: SurfaceTap,
    ) -> Result<Decoder> {
        let output = match tap.color {
            PresentationColor::Sdr709 => Output::Presented {
                luma_marker_readback: false,
            },
            PresentationColor::Pq2020 => Output::Hdr(HdrOutput::Pq),
            PresentationColor::PqToSdr709 => Output::Hdr(HdrOutput::Sdr),
        };
        ensure!(
            !matches!(output, Output::Hdr(_))
                || matches!(codec, media::Codec::Av1 | media::Codec::H265),
            "{} cannot carry HDR video",
            codec.name()
        );
        Decoder::create(nv_codec(codec)?, coded, output, Some(self.0), Some(tap))
    }

    #[cfg(feature = "windows-capture")]
    pub fn open_vp8_presented(self, coded: (u32, u32), tap: SurfaceTap) -> Result<Decoder> {
        Decoder::create(
            nv::cudaVideoCodec::VP8,
            coded,
            Output::Presented {
                luma_marker_readback: false,
            },
            Some(self.0),
            Some(tap),
        )
    }

    /// Opt-in 10-bit decoder for limited-range BT.2020 PQ 4:2:0 AV1. Every
    /// frame is decoded to P016 at the full coded size; pictures carry
    /// `hdr` samples and an empty `luma`.
    pub fn open_hdr(self, coded: (u32, u32), mode: HdrOutput) -> Result<Decoder> {
        Decoder::create(
            nv::cudaVideoCodec::AV1,
            coded,
            Output::Hdr(mode),
            Some(self.0),
            #[cfg(feature = "windows-capture")]
            None,
        )
    }

    /// Present full-resolution P016 AV1 on a PQ or tone-mapped SDR viewer.
    /// Both paths also return independent CUDA samples for colour verification.
    #[cfg(feature = "windows-capture")]
    pub fn open_hdr_presented(
        self,
        coded: (u32, u32),
        mode: HdrOutput,
        tap: SurfaceTap,
    ) -> Result<Decoder> {
        Decoder::create(
            nv::cudaVideoCodec::AV1,
            coded,
            Output::Hdr(mode),
            Some(self.0),
            Some(tap),
        )
    }

    /// Opt-in full-resolution 8-bit SDR decoder wired to one tile of a
    /// `PresentationSink`. NVDEC decodes at full `coded` dimensions into NV12
    /// and copies each mapped surface into `tap` on GPU before unmapping.
    ///
    /// When `luma_marker_readback` is `true`, `Picture.luma` also receives the
    /// 512x16 marker patch sampled from the full-resolution Y plane so callers
    /// can keep existing per-track decoder observation alongside post-render
    /// DXGI backbuffer verification.
    #[cfg(feature = "windows-capture")]
    pub fn open_presented(
        self,
        coded: (u32, u32),
        tap: SurfaceTap,
        luma_marker_readback: bool,
    ) -> Result<Decoder> {
        Decoder::create(
            nv::cudaVideoCodec::AV1,
            coded,
            Output::Presented {
                luma_marker_readback,
            },
            Some(self.0),
            Some(tap),
        )
    }

    /// Allocate the decoder as soon as the authenticated format is known.
    /// Attach the presentation tile before any bitstream can reach NVDEC.
    #[cfg(feature = "windows-capture")]
    pub fn open_pending_presentation(
        self,
        coded: (u32, u32),
        luma_marker_readback: bool,
        acquire_tile: impl FnOnce() -> Result<SurfaceTap>,
    ) -> Result<Decoder> {
        let mut decoder = Decoder::create(
            nv::cudaVideoCodec::AV1,
            coded,
            Output::Presented {
                luma_marker_readback,
            },
            Some(self.0),
            None,
        )?;
        let tile = acquire_tile()?;
        ensure!(
            tile.color == PresentationColor::Sdr709,
            "SDR decoder requires an SDR tile"
        );
        // The parser has returned from construction and has received no packets.
        decoder.state_mut().tap = Some(tile);
        Ok(decoder)
    }
}

fn valid_dimensions((w, h): (u32, u32)) -> bool {
    (2..=4096).contains(&w) && (2..=2160).contains(&h) && w.is_multiple_of(2) && h.is_multiple_of(2)
}

/// Fit the coded image into the existing slot canvas using even YUV420 coordinates.
fn fitted_rect((w, h): (u32, u32), (cw, ch): (u32, u32)) -> nv::CUVIDRECT {
    let (tw, th) = if w * ch > h * cw {
        (cw, (cw * h / w).max(2) & !1)
    } else {
        ((ch * w / h).max(2) & !1, ch)
    };
    let left = ((cw - tw) / 2) & !1;
    let top = ((ch - th) / 2) & !1;
    nv::CUVIDRECT {
        left: left as i16,
        top: top as i16,
        right: (left + tw) as i16,
        bottom: (top + th) as i16,
    }
}

/// Ask the driver what the current device decodes for one 4:2:0 codec and
/// bit depth. Requires the CUDA context to be current.
fn decoder_caps(nv: &CuvidApi, codec: nv::cudaVideoCodec, pq: bool) -> Result<nv::CUVIDDECODECAPS> {
    // Plain C data; the IN fields are set below and the rest must be zero.
    let mut caps: nv::CUVIDDECODECAPS = unsafe { std::mem::zeroed() };
    caps.eCodecType = codec;
    caps.eChromaFormat = nv::cudaVideoChromaFormat::YUV420;
    caps.nBitDepthMinus8 = if pq { 2 } else { 0 };
    check(
        unsafe { (nv.cuvidGetDecoderCaps)(&mut caps) },
        "cuvidGetDecoderCaps",
    )?;
    Ok(caps)
}

/// The surface format this module maps for an 8-bit or a PQ stream.
fn output_format(pq: bool) -> nv::cudaVideoSurfaceFormat {
    if pq {
        nv::cudaVideoSurfaceFormat::P016
    } else {
        nv::cudaVideoSurfaceFormat::NV12
    }
}

fn caps_support_output(caps: &nv::CUVIDDECODECAPS, pq: bool) -> bool {
    caps.bIsSupported != 0 && caps.nOutputFormatMask & 1u16 << output_format(pq).0 != 0
}

fn caps_fit(caps: &nv::CUVIDDECODECAPS, coded: (u32, u32)) -> bool {
    coded.0 <= caps.nMaxWidth
        && coded.1 <= caps.nMaxHeight
        && coded.0 >= u32::from(caps.nMinWidth)
        && coded.1 >= u32::from(caps.nMinHeight)
        && coded.0.div_ceil(16) * coded.1.div_ceil(16) <= caps.nMaxMBCount
}

/// Confirm hardware support for the stream's codec, surface format, and size.
fn check_caps(nv: &CuvidApi, coded: (u32, u32), codec: nv::cudaVideoCodec, pq: bool) -> Result<()> {
    let caps = decoder_caps(nv, codec, pq)?;
    ensure!(
        caps_support_output(&caps, pq),
        "GPU lacks {codec:?} decode to {:?}",
        output_format(pq)
    );
    ensure!(
        caps_fit(&caps, coded),
        "{}x{} is outside the GPU's {codec:?} decode limits",
        coded.0,
        coded.1
    );
    Ok(())
}

/// Every video codec this module can decode, most efficient first.
const PLAYBACK_CODECS: [media::Codec; 5] = [
    media::Codec::Av1,
    media::Codec::H265,
    media::Codec::H264,
    media::Codec::Vp9,
    media::Codec::Vp8,
];

/// A small whole-macroblock size inside the reported limits for a trial
/// decoder, or `None` if the caps describe no usable 8-bit NV12 decoder.
fn trial_size(caps: &nv::CUVIDDECODECAPS) -> Option<(u32, u32)> {
    let size = (
        u32::from(caps.nMinWidth).max(320).next_multiple_of(16),
        u32::from(caps.nMinHeight).max(192).next_multiple_of(16),
    );
    (caps_support_output(caps, false) && caps_fit(caps, size)).then_some(size)
}

/// Create and destroy one idle 8-bit decoder: the driver has to allocate a
/// real NVDEC session, which a caps answer alone does not prove.
fn trial_decoder(nv: &CuvidApi, codec: nv::cudaVideoCodec) -> Result<()> {
    let caps = decoder_caps(nv, codec, false)?;
    let size = trial_size(&caps).with_context(|| format!("GPU lacks 8-bit {codec:?} decode"))?;
    // Plain C data: zero is valid for every field the driver reads.
    let mut config: nv::CUVIDDECODECREATEINFO = unsafe { std::mem::zeroed() };
    config.CodecType = codec;
    config.ChromaFormat = nv::cudaVideoChromaFormat::YUV420;
    (config.ulWidth, config.ulHeight) = size;
    (config.ulMaxWidth, config.ulMaxHeight) = size;
    (config.ulTargetWidth, config.ulTargetHeight) = size;
    config.ulNumDecodeSurfaces = DECODE_SURFACES;
    config.ulNumOutputSurfaces = 1;
    config.ulCreationFlags = nv::cudaVideoCreate_PreferCUVID;
    let mut decoder = ptr::null_mut();
    check(
        unsafe { (nv.cuvidCreateDecoder)(&mut decoder, &mut config) },
        "cuvidCreateDecoder",
    )?;
    ensure!(!decoder.is_null(), "cuvidCreateDecoder returned no decoder");
    unsafe {
        (nv.cuvidDestroyDecoder)(decoder);
    }
    Ok(())
}

/// The codecs this machine's NVDEC can play right now, most efficient first.
///
/// Nothing is assumed from the GPU model or driver version: each codec is
/// listed only if the driver reports 8-bit 4:2:0 decode to NV12 and then
/// creates a small decoder for it. A codec the device lacks, or cannot open at
/// this moment, is left out. The probe is not cached; it briefly holds one
/// NVDEC session per codec and no bitstream is decoded.
///
/// Fails only when no NVIDIA decode device can be used at all: the driver is
/// missing, or its CUDA context cannot be created.
pub fn playback_codecs() -> Result<Vec<media::Codec>> {
    let primary = Primary::retain()?;
    let nv = mini_nvcodec::require_cuvid()?;
    let _current = primary.enter()?;
    let mut working = Vec::new();
    for codec in PLAYBACK_CODECS {
        if trial_decoder(nv, nv_codec(codec)?).is_ok() {
            working.push(codec);
        }
    }
    Ok(working)
}

impl Decoder {
    /// Prepare the hardware from the publisher's declared dimensions. The
    /// first real sequence header must independently confirm that format.
    pub fn new(coded: (u32, u32), readback: LumaReadback) -> Result<Self> {
        Self::create(
            nv::cudaVideoCodec::AV1,
            coded,
            Output::Luma(readback),
            None,
            #[cfg(feature = "windows-capture")]
            None,
        )
    }

    /// Convenience constructor for a full-resolution 8-bit SDR decoder wired
    /// into one tile of a `PresentationSink`.
    #[cfg(feature = "windows-capture")]
    pub fn new_presented(
        coded: (u32, u32),
        tap: SurfaceTap,
        luma_marker_readback: bool,
    ) -> Result<Self> {
        Self::create(
            nv::cudaVideoCodec::AV1,
            coded,
            Output::Presented {
                luma_marker_readback,
            },
            None,
            Some(tap),
        )
    }

    fn create(
        codec: nv::cudaVideoCodec,
        coded: (u32, u32),
        output: Output,
        prepared: Option<Primary>,
        #[cfg(feature = "windows-capture")] tap: Option<SurfaceTap>,
    ) -> Result<Self> {
        Self::create_scaled(
            codec,
            coded,
            output,
            prepared,
            None,
            #[cfg(feature = "windows-capture")]
            tap,
        )
    }

    fn create_scaled(
        codec: nv::cudaVideoCodec,
        coded: (u32, u32),
        output: Output,
        prepared: Option<Primary>,
        presentation_target: Option<(u32, u32)>,
        #[cfg(feature = "windows-capture")] tap: Option<SurfaceTap>,
    ) -> Result<Self> {
        ensure!(valid_dimensions(coded), "invalid decoder dimensions");
        #[cfg(feature = "windows-capture")]
        if let Some(tap) = &tap {
            let expected = match output {
                Output::Hdr(HdrOutput::Pq) => PresentationColor::Pq2020,
                Output::Hdr(HdrOutput::Sdr) => PresentationColor::PqToSdr709,
                _ => PresentationColor::Sdr709,
            };
            ensure!(
                tap.color == expected,
                "decoder and presentation colour modes differ"
            );
        }
        // Diagnostic presentation keeps its first canvas across sequence changes.
        // Diagnostics without a tap sample their requested readback or source size.
        let target = match output {
            Output::Luma(readback) => {
                ensure!(
                    valid_dimensions(readback.output),
                    "invalid decoder dimensions"
                );
                ensure!(
                    (1..=readback.output.0).contains(&readback.region.0)
                        && (1..=readback.output.1).contains(&readback.region.1),
                    "invalid luma readback region"
                );
                readback.output
            }
            Output::Hdr(_) => presentation_target.unwrap_or(coded),
            #[cfg(feature = "windows-capture")]
            Output::Presented { .. } => presentation_target.unwrap_or(coded),
        };
        #[cfg(feature = "windows-capture")]
        let readback = tap.as_ref().is_none_or(|t| t.readback);
        #[cfg(not(feature = "windows-capture"))]
        let readback = true;
        let primary = match prepared {
            Some(primary) => primary,
            None => Primary::retain()?,
        };
        let nv = mini_nvcodec::require_cuvid()?;
        let state = Box::into_raw(Box::new(State {
            nv,
            cuda: primary.api,
            decoder: ptr::null_mut(),
            stream: ptr::null_mut(),
            coded,
            target,
            canvas: presentation_target,
            allocated: None,
            surfaces: DECODE_SURFACES,
            codec,
            output,
            gpu: None,
            #[cfg(feature = "windows-capture")]
            tap,
            #[cfg(feature = "windows-capture")]
            quality_fps: None,
            #[cfg(feature = "windows-capture")]
            quality_first: true,
            pictures: Vec::new(),
            error: None,
            staging: Vec::new(),
            sequenced: false,
            ending: false,
            closing: false,
        }));
        // From here every early return runs Drop, which releases whatever
        // was created. Handles are stored only after the call succeeded, so
        // a failed create never leaves an undefined handle behind.
        let mut result = Self {
            primary,
            parser: ptr::null_mut(),
            state,
            ended: false,
        };
        let _current = result.primary.enter()?;
        // C structs contain only pointers, integers and transparent integer
        // wrappers. Zero the reserved fields before the driver reads them.
        unsafe {
            let mut stream = ptr::null_mut();
            check(
                (result.primary.api.cuStreamCreate)(&mut stream, 1),
                "cuStreamCreate",
            )?;
            (*state).stream = stream;
            // Fail before any bitstream arrives if the GPU cannot decode this
            // codec at the declared size.
            check_caps(nv, coded, codec, matches!(output, Output::Hdr(_)))?;
            if let Output::Hdr(mode) = output
                && readback
            {
                (*state).gpu = Some(hdr::Gpu::create(result.primary.api, target, mode)?);
            }
            if !sized_by_sequence(codec) {
                // No parser exists yet, so nothing else references State.
                (*state).create_decoder(coded, DECODE_SURFACES)?;
            }
            let mut params: nv::CUVIDPARSERPARAMS = std::mem::zeroed();
            params.CodecType = codec;
            params.ulMaxNumDecodeSurfaces = DECODE_SURFACES;
            params.pUserData = state.cast();
            params.pfnSequenceCallback = Some(sequence);
            params.pfnDecodePicture = Some(decode_picture);
            params.pfnDisplayPicture = Some(display);
            let mut parser = ptr::null_mut();
            check(
                (nv.cuvidCreateVideoParser)(&mut parser, &mut params),
                "cuvidCreateVideoParser",
            )?;
            result.parser = parser;
        }
        Ok(result)
    }

    /// Start a new independent sequence on this authenticated publication. Keep
    /// staging ownership. Embedded tiles fit in D3D at the actual new resolution.
    /// Fixed-size diagnostic canvases keep their existing readback geometry.
    #[cfg(feature = "windows-capture")]
    pub(crate) fn resize_presentation(mut self, coded: (u32, u32)) -> Result<Self> {
        let state = self.state_mut();
        let tap = state
            .tap
            .take()
            .context("decoder has no presentation slot")?;
        let (target, codec, output, quality_fps) =
            (state.target, state.codec, state.output, state.quality_fps);
        // Parser callbacks are synchronous. All staging copies from the old
        // decoder completed before decode() returned; its tap is still owned here.
        drop(self);
        let mut replacement =
            Self::create_scaled(codec, coded, output, None, (!tap.embedded).then_some(target), Some(tap))?;
        replacement.state_mut().quality_fps = quality_fps;
        Ok(replacement)
    }

    #[cfg(feature = "windows-capture")]
    pub fn enable_quality_samples(&mut self, fps: u32) -> Result<()> {
        let state = unsafe { &mut *self.state };
        ensure!(
            matches!(state.output, Output::Presented { .. }) && (1..=120).contains(&fps),
            "quality sampling requires full-resolution SDR presentation"
        );
        state.quality_fps = Some(fps);
        Ok(())
    }

    pub fn decode(&mut self, payload: &[u8], timestamp: i64) -> Result<Vec<Picture>> {
        ensure!(
            !self.ended && !payload.is_empty(),
            "decoder is closed or input is empty"
        );
        self.parse(
            payload,
            timestamp,
            nv::CUVID_PKT_TIMESTAMP | nv::CUVID_PKT_ENDOFPICTURE,
        )
    }

    pub fn finish(&mut self) -> Result<Vec<Picture>> {
        ensure!(!self.ended, "decoder is already closed");
        self.ended = true;
        self.state_mut().ending = true;
        self.parse(&[], 0, nv::CUVID_PKT_ENDOFSTREAM)
    }

    /// Pictures that were read back before `decode` or `finish` failed. They
    /// are kept so the caller can still account for what was displayed.
    pub fn take_pictures(&mut self) -> Vec<Picture> {
        std::mem::take(&mut self.state_mut().pictures)
    }

    /// Only valid outside cuvidParseVideoData, when no callback can run.
    fn state_mut(&mut self) -> &mut State {
        // SAFETY: state is live until Drop, and &mut self excludes callbacks.
        unsafe { &mut *self.state }
    }

    fn parse(&mut self, payload: &[u8], timestamp: i64, flags: u32) -> Result<Vec<Picture>> {
        let _current = self.primary.enter()?;
        let mut packet = nv::CUVIDSOURCEDATAPACKET {
            flags,
            timestamp,
            payload: if payload.is_empty() {
                ptr::null()
            } else {
                payload.as_ptr()
            },
            payload_size: u32::try_from(payload.len())?,
        };
        let nv = self.state_mut().nv;
        // No reference to State is held across the call; callbacks own it.
        let status = unsafe { (nv.cuvidParseVideoData)(self.parser, &mut packet) };
        // On failure, pictures read back before it stay for take_pictures.
        if let Some(error) = self.state_mut().error.take() {
            self.ended = true;
            return Err(error);
        }
        if let Err(e) = check(status, "cuvidParseVideoData") {
            self.ended = true;
            return Err(e);
        }
        Ok(self.take_pictures())
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let Ok(_current) = self.primary.enter() else {
            // Without the context nothing can be destroyed. A live parser may
            // still reference State, so leak it rather than leave it dangling.
            if self.parser.is_null() {
                drop(unsafe { Box::from_raw(self.state) });
            }
            return;
        };
        unsafe {
            (*self.state).closing = true;
            if !self.parser.is_null() {
                ((*self.state).nv.cuvidDestroyVideoParser)(self.parser);
                self.parser = ptr::null_mut();
            }
            let mut state = Box::from_raw(self.state);
            if !state.decoder.is_null() {
                (state.nv.cuvidDestroyDecoder)(state.decoder);
            }
            // Every sample/tap call synchronised the stream, so no GPU work can
            // still reference these resources. Drop the tap explicitly before
            // destroying the stream and popping the CUDA context.
            #[cfg(feature = "windows-capture")]
            drop(state.tap.take());
            if let Some(gpu) = state.gpu.as_mut() {
                gpu.release();
            }
            if !state.stream.is_null() {
                (self.primary.api.cuStreamDestroy_v2)(state.stream);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(coded: (u32, u32)) -> nv::CUVIDEOFORMAT {
        // Plain C data: zero is a valid value for every field.
        let mut format: nv::CUVIDEOFORMAT = unsafe { std::mem::zeroed() };
        format.codec = nv::cudaVideoCodec::AV1;
        format.chroma_format = nv::cudaVideoChromaFormat::YUV420;
        format.progressive_sequence = 1;
        format.min_num_decode_surfaces = 8;
        (format.coded_width, format.coded_height) = coded;
        format.display_area.right = coded.0 as i32;
        format.display_area.bottom = coded.1 as i32;
        format
    }

    #[test]
    fn declared_full_frame_is_accepted() {
        validate_format(
            &format((1280, 720)),
            (1280, 720),
            nv::cudaVideoCodec::AV1,
            false,
        )
        .unwrap();
    }

    #[test]
    fn cropped_or_offset_visible_area_is_rejected() {
        let mut cropped = format((1280, 720));
        cropped.display_area.bottom = 716;
        assert!(validate_format(&cropped, (1280, 720), nv::cudaVideoCodec::AV1, false).is_err());
        let mut offset = format((1280, 720));
        offset.display_area.left = 2;
        assert!(validate_format(&offset, (1280, 720), nv::cudaVideoCodec::AV1, false).is_err());
    }

    #[test]
    fn format_mismatches_are_rejected() {
        assert!(
            validate_format(
                &format((1280, 720)),
                (1920, 1080),
                nv::cudaVideoCodec::AV1,
                false
            )
            .is_err()
        );
        let mut deep = format((1280, 720));
        deep.bit_depth_luma_minus8 = 2;
        assert!(validate_format(&deep, (1280, 720), nv::cudaVideoCodec::AV1, false).is_err());
        let mut hungry = format((1280, 720));
        hungry.min_num_decode_surfaces = DECODE_SURFACES as u8 + 1;
        assert!(validate_format(&hungry, (1280, 720), nv::cudaVideoCodec::AV1, false).is_err());
    }

    #[test]
    fn hdr_requires_ten_bit_pq_and_eight_bit_rejects_it() {
        let mut pq = format((3840, 2160));
        pq.bit_depth_luma_minus8 = 2;
        pq.bit_depth_chroma_minus8 = 2;
        let signal = &mut pq.video_signal_description;
        signal.color_primaries = 9;
        signal.transfer_characteristics = 16;
        signal.matrix_coefficients = 9;
        validate_format(&pq, (3840, 2160), nv::cudaVideoCodec::AV1, true).unwrap();
        assert!(validate_format(&pq, (3840, 2160), nv::cudaVideoCodec::AV1, false).is_err());
        assert!(
            validate_format(
                &format((3840, 2160)),
                (3840, 2160),
                nv::cudaVideoCodec::AV1,
                true
            )
            .is_err()
        );
        let mut cropped = pq;
        cropped.display_area.bottom = 2156;
        assert!(validate_format(&cropped, (3840, 2160), nv::cudaVideoCodec::AV1, true).is_err());
    }

    #[test]
    fn block_padded_codecs_accept_a_padded_picture_showing_the_declared_area() {
        for codec in [
            nv::cudaVideoCodec::H264,
            nv::cudaVideoCodec::HEVC,
            nv::cudaVideoCodec::VP9,
        ] {
            assert!(sized_by_sequence(codec));
            let mut padded = format((1920, 1088));
            padded.codec = codec;
            padded.display_area.bottom = 1080;
            validate_format(&padded, (1920, 1080), codec, false).unwrap();
            // An exact picture needs no padding at all.
            let mut exact = format((1280, 720));
            exact.codec = codec;
            validate_format(&exact, (1280, 720), codec, false).unwrap();
            // The visible area still has to be the declared one, at the origin.
            assert!(validate_format(&padded, (1920, 1088), codec, false).is_err());
            assert!(validate_format(&padded, (1920, 1072), codec, false).is_err());
            let mut offset = padded;
            (offset.display_area.top, offset.display_area.bottom) = (8, 1088);
            assert!(validate_format(&offset, (1920, 1080), codec, false).is_err());
            // More than one coding block of padding is a different stream.
            let mut distant = format((1920, 1144));
            distant.codec = codec;
            distant.display_area.bottom = 1080;
            assert!(validate_format(&distant, (1920, 1080), codec, false).is_err());
            let mut smaller = format((1904, 1080));
            smaller.codec = codec;
            smaller.display_area.right = 1920;
            assert!(validate_format(&smaller, (1920, 1080), codec, false).is_err());
            // Their surfaces are sized from the sequence, up to the driver limit.
            padded.min_num_decode_surfaces = MAX_DECODE_SURFACES as u8;
            validate_format(&padded, (1920, 1080), codec, false).unwrap();
            padded.min_num_decode_surfaces += 1;
            assert!(validate_format(&padded, (1920, 1080), codec, false).is_err());
            // Interlaced, 4:2:2, deep or mislabelled sequences never decode.
            let mut wrong = exact;
            wrong.progressive_sequence = 0;
            assert!(validate_format(&wrong, (1280, 720), codec, false).is_err());
            wrong = exact;
            wrong.chroma_format = nv::cudaVideoChromaFormat::YUV422;
            assert!(validate_format(&wrong, (1280, 720), codec, false).is_err());
            wrong = exact;
            wrong.bit_depth_luma_minus8 = 2;
            assert!(validate_format(&wrong, (1280, 720), codec, false).is_err());
            assert!(validate_format(&exact, (1280, 720), nv::cudaVideoCodec::AV1, false).is_err());
        }
        // AV1 and VP8 keep their fixed surfaces: no arbitrary padding.
        assert!(!sized_by_sequence(nv::cudaVideoCodec::AV1));
        assert!(!sized_by_sequence(nv::cudaVideoCodec::VP8));
        let mut padded = format((1920, 1088));
        padded.display_area.bottom = 1080;
        assert!(validate_format(&padded, (1920, 1080), nv::cudaVideoCodec::AV1, false).is_err());
    }

    #[test]
    fn padded_h265_pq_is_accepted_only_on_the_hdr_path() {
        let mut pq = format((3840, 2176));
        pq.codec = nv::cudaVideoCodec::HEVC;
        pq.display_area.bottom = 2160;
        pq.bit_depth_luma_minus8 = 2;
        pq.bit_depth_chroma_minus8 = 2;
        let signal = &mut pq.video_signal_description;
        signal.color_primaries = 9;
        signal.transfer_characteristics = 16;
        signal.matrix_coefficients = 9;
        validate_format(&pq, (3840, 2160), nv::cudaVideoCodec::HEVC, true).unwrap();
        assert!(validate_format(&pq, (3840, 2160), nv::cudaVideoCodec::HEVC, false).is_err());
        pq.video_signal_description.transfer_characteristics = 18;
        assert!(validate_format(&pq, (3840, 2160), nv::cudaVideoCodec::HEVC, true).is_err());
    }

    #[test]
    fn every_playback_codec_maps_to_its_own_nvdec_codec() {
        let mapped: Vec<_> = PLAYBACK_CODECS
            .iter()
            .map(|codec| nv_codec(*codec).unwrap())
            .collect();
        assert_eq!(
            mapped,
            [
                nv::cudaVideoCodec::AV1,
                nv::cudaVideoCodec::HEVC,
                nv::cudaVideoCodec::H264,
                nv::cudaVideoCodec::VP9,
                nv::cudaVideoCodec::VP8,
            ]
        );
        assert!(nv_codec(media::Codec::Opus).is_err());
    }

    fn caps(supported: bool, mask: u16, min: (u16, u16), max: (u32, u32)) -> nv::CUVIDDECODECAPS {
        // Plain C data: zero is a valid value for every field.
        let mut caps: nv::CUVIDDECODECAPS = unsafe { std::mem::zeroed() };
        caps.bIsSupported = u8::from(supported);
        caps.nOutputFormatMask = mask;
        (caps.nMinWidth, caps.nMinHeight) = min;
        (caps.nMaxWidth, caps.nMaxHeight) = max;
        caps.nMaxMBCount = max.0.div_ceil(16) * max.1.div_ceil(16);
        caps
    }

    #[test]
    fn a_codec_is_only_tried_when_its_caps_describe_an_nv12_decoder() {
        const NV12: u16 = 1;
        const P016: u16 = 2;
        // What the driver writes for an unsupported codec: all zero.
        assert_eq!(trial_size(&caps(false, 0, (0, 0), (0, 0))), None);
        assert_eq!(trial_size(&caps(false, NV12, (48, 16), (4096, 4096))), None);
        assert_eq!(trial_size(&caps(true, P016, (48, 16), (4096, 4096))), None);
        assert_eq!(
            trial_size(&caps(true, NV12 | P016, (48, 16), (4096, 4096))),
            Some((320, 192))
        );
        // The trial respects the reported minimum and stays whole macroblocks.
        assert_eq!(
            trial_size(&caps(true, NV12, (500, 300), (8192, 8192))),
            Some((512, 304))
        );
        assert_eq!(trial_size(&caps(true, NV12, (48, 16), (256, 4096))), None);
        let mut starved = caps(true, NV12, (48, 16), (4096, 4096));
        starved.nMaxMBCount = 20 * 12 - 1;
        assert_eq!(trial_size(&starved), None);
    }

    #[test]
    fn stream_sizes_are_checked_against_every_reported_limit() {
        let limits = caps(true, 1, (144, 144), (4096, 2304));
        assert!(caps_support_output(&limits, false) && !caps_support_output(&limits, true));
        assert!(caps_fit(&limits, (144, 144)) && caps_fit(&limits, (4096, 2304)));
        for outside in [(142, 144), (144, 142), (4098, 2304), (4096, 2306)] {
            assert!(!caps_fit(&limits, outside));
        }
    }

    /// Split a fixture at its access unit delimiters.
    fn access_units<'a>(data: &'a [u8], delimiter: &[u8]) -> Vec<&'a [u8]> {
        let mut starts: Vec<_> = (0..data.len())
            .filter(|&at| data[at..].starts_with(delimiter))
            .collect();
        starts.push(data.len());
        starts.windows(2).map(|pair| &data[pair[0]..pair[1]]).collect()
    }

    fn ivf_frames(mut bytes: &[u8]) -> Vec<&[u8]> {
        let mut frames = Vec::new();
        bytes = &bytes[32..];
        while !bytes.is_empty() {
            let len = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
            frames.push(&bytes[12..12 + len]);
            bytes = &bytes[12 + len..];
        }
        frames
    }

    /// Every fixture is a dark left half and a light right half, as coded luma.
    fn decode_fixture(
        codec: media::Codec,
        size: (u32, u32),
        units: &[&[u8]],
        luma: (u8, u8),
    ) -> Result<()> {
        let mut decoder = Device::prepare()?.open_codec(
            codec,
            size,
            LumaReadback {
                output: size,
                region: size,
            },
        )?;
        let mut pictures = Vec::new();
        for (index, unit) in units.iter().enumerate() {
            pictures.extend(decoder.decode(unit, index as i64 * 3000)?);
        }
        pictures.extend(decoder.finish()?);
        ensure!(
            pictures.len() == units.len(),
            "{} pictures from {} units",
            pictures.len(),
            units.len()
        );
        let (w, h) = (size.0 as usize, size.1 as usize);
        for (index, frame) in pictures.iter().enumerate() {
            ensure!(
                frame.timestamp == index as i64 * 3000 && frame.luma.len() == w * h,
                "picture identity or geometry changed"
            );
            // The last visible row proves the block padding was cropped away.
            for y in [h / 2, h - 1] {
                let row = &frame.luma[y * w..(y + 1) * w];
                ensure!(
                    row[w / 4].abs_diff(luma.0) <= 4 && row[3 * w / 4].abs_diff(luma.1) <= 4,
                    "decoded luma mismatch at frame {index} row {y}: {} {}",
                    row[w / 4],
                    row[3 * w / 4]
                );
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires H.264-capable NVDEC"]
    fn generated_h264_key_and_delta_decode_with_cropped_padding() -> Result<()> {
        let stream = include_bytes!("decoder/codecs/h264-320x180.h264");
        let units = access_units(stream, &[0, 0, 0, 1, 0x09]);
        ensure!(units.len() == 2, "two access units required");
        decode_fixture(media::Codec::H264, (320, 180), &units, (68, 179))?;
        let exact = include_bytes!("decoder/codecs/h264-256x192.h264");
        decode_fixture(media::Codec::H264, (256, 192), &[&exact[..]], (76, 179))
    }

    #[test]
    #[ignore = "requires H.265-capable NVDEC"]
    fn generated_h265_key_and_delta_decode_with_cropped_padding() -> Result<()> {
        let stream = include_bytes!("decoder/codecs/h265-320x180.h265");
        let units = access_units(stream, &[0, 0, 0, 1, 0x46]);
        ensure!(units.len() == 2, "two access units required");
        decode_fixture(media::Codec::H265, (320, 180), &units, (68, 179))
    }

    #[test]
    #[ignore = "requires VP9-capable NVDEC"]
    fn generated_vp9_key_and_delta_decode() -> Result<()> {
        let frames = ivf_frames(include_bytes!("decoder/codecs/vp9-320x180.ivf"));
        ensure!(frames.len() == 2, "two frames required");
        decode_fixture(media::Codec::Vp9, (320, 180), &frames, (68, 179))
    }

    #[test]
    #[ignore = "requires H.264-capable NVDEC"]
    fn h264_sequence_that_contradicts_the_declaration_fails_safely() -> Result<()> {
        let stream = include_bytes!("decoder/codecs/h264-320x180.h264");
        let units = access_units(stream, &[0, 0, 0, 1, 0x09]);
        let readback = LumaReadback {
            output: (320, 180),
            region: (320, 180),
        };
        // Declared 320x176: the sequence shows 320x180 and must be refused
        // before any surface exists.
        let mut decoder =
            Device::prepare()?.open_codec(media::Codec::H264, (320, 176), readback)?;
        assert!(decoder.decode(units[0], 0).is_err());
        assert!(decoder.decode(units[1], 3000).is_err(), "decoder stays closed");
        // A delta picture without a sequence produces nothing and no crash.
        let mut decoder =
            Device::prepare()?.open_codec(media::Codec::H264, (320, 180), readback)?;
        let orphan = decoder.decode(units[1], 0);
        assert!(orphan.is_err() || orphan.is_ok_and(|pictures| pictures.is_empty()));
        Ok(())
    }

    #[test]
    #[ignore = "requires an NVIDIA decode device"]
    fn probed_playback_codecs_are_distinct_and_each_opens_a_decoder() -> Result<()> {
        let codecs = playback_codecs()?;
        for (index, codec) in codecs.iter().enumerate() {
            ensure!(PLAYBACK_CODECS.contains(codec) && !codecs[..index].contains(codec));
            let readback = LumaReadback {
                output: (320, 192),
                region: (320, 192),
            };
            Device::prepare()?.open_codec(*codec, (320, 192), readback)?;
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires VP8-capable NVDEC"]
    fn generated_vp8_key_and_delta_reach_distinct_decoded_luma() -> Result<()> {
        let mut decoder = Device::prepare()?.open_vp8(
            (320, 180),
            LumaReadback {
                output: (320, 180),
                region: (320, 180),
            },
        )?;
        let mut bytes = &include_bytes!("decoder/vp8.ivf")[32..];
        let mut pictures = Vec::new();
        for pts in [0, 3000] {
            let len = u32::from_le_bytes(bytes[..4].try_into()?) as usize;
            pictures.extend(decoder.decode(&bytes[12..12 + len], pts)?);
            bytes = &bytes[12 + len..];
        }
        pictures.extend(decoder.finish()?);
        ensure!(
            bytes.is_empty() && pictures.len() == 2,
            "two generated pictures required"
        );
        for (index, frame) in pictures.iter().enumerate() {
            ensure!(
                frame.timestamp == index as i64 * 3000 && frame.luma.len() == 320 * 180,
                "VP8 picture identity or geometry changed"
            );
            let row = &frame.luma[90 * 320..91 * 320];
            ensure!(
                row[80].abs_diff((32 + index * 48) as u8) <= 3 && row[240].abs_diff(204) <= 3,
                "VP8 decoded luma mismatch at frame {index}: {} {}",
                row[80],
                row[240]
            );
        }
        Ok(())
    }

    #[cfg(feature = "windows-capture")]
    #[test]
    #[ignore = "requires VP8-capable NVDEC and a Windows presentation adapter"]
    fn generated_vp8_resolution_change_reuses_tile_and_fits_new_aspect_ratio() -> Result<()> {
        let mut sink = PresentationSink::open_playback(
            PresentationConfig {
                tile_size: (320, 180),
                ..Default::default()
            },
            [crate::client::publish::VideoColor::Sdr; 2],
        )?;
        let tap = sink.take_tap(Slot::Left)?;
        let mut decoder = Decoder::create(
            nv::cudaVideoCodec::VP8,
            (320, 180),
            Output::Presented {
                luma_marker_readback: true,
            },
            None,
            Some(tap),
        )?;
        let first = include_bytes!("decoder/vp8.ivf");
        let key_len = u32::from_le_bytes(first[32..36].try_into()?) as usize;
        let before = decoder.decode(&first[44..44 + key_len], 0)?;
        assert_eq!(before.len(), 1);
        let mut decoder = decoder.resize_presentation((160, 120))?;
        let after = decoder.decode(&include_bytes!("decoder/vp8-resized.ivf")[44..], 3000)?;
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].timestamp, 3000);
        // Patch readback samples the first 512/640 of each output row. The
        // 4:3 frame occupies x=40..280 inside the original 320x180 canvas.
        let row = &after[0].luma[8 * 512..9 * 512];
        ensure!(
            row[10] <= 20 && row[128].abs_diff(70) <= 4 && row[480].abs_diff(190) <= 4,
            "expected left pillarbox then 70/190 luma; got {}, {}, {}",
            row[10],
            row[128],
            row[480]
        );
        drop(decoder);
        let report = sink.finish()?;
        assert_eq!(report.slots[0].submitted_from_decoder, 2);
        assert!(report.successful_presents > 0);
        Ok(())
    }

    #[cfg(feature = "windows-capture")]
    #[test]
    #[ignore = "requires AV1/P016 NVDEC and a Windows SDR presentation adapter"]
    fn generated_av1_pq_resize_preserves_surface_geometry_and_neutral_signal() -> Result<()> {
        let mut sink = PresentationSink::open(PresentationConfig {
            tile_size: (320, 180),
            color: PresentationColor::PqToSdr709,
            ..Default::default()
        })?;
        let tap = sink.take_tap(Slot::Left)?;
        let mut decoder = Device::prepare()?.open_hdr_presented((320, 180), HdrOutput::Sdr, tap)?;
        let first = decoder.decode(&include_bytes!("decoder/resize/pq-320x180.ivf")[44..], 0)?;
        let mut decoder = decoder.resize_presentation((256, 192))?;
        let second =
            decoder.decode(&include_bytes!("decoder/resize/pq-256x192.ivf")[44..], 3000)?;
        for (pics, expected_pts, left_bar) in [(&first, 0, false), (&second, 3000, true)] {
            assert_eq!(pics.len(), 1);
            assert_eq!(pics[0].timestamp, expected_pts);
            let samples = pics[0].hdr.context("no HDR readback")?;
            // The first patch lies in the left pillar after the 4:3 resize.
            let expected = if left_bar {
                0
            } else {
                u16::from(hdr::sdr_gray_for_pq_code(195))
            };
            assert!(
                samples.patches[0].abs_diff(expected) <= 3,
                "left patch: {:?}",
                samples.patches
            );
            for (i, code) in [(1, 195), (2, 195), (3, 636), (4, 636)] {
                assert!(
                    samples.patches[i].abs_diff(u16::from(hdr::sdr_gray_for_pq_code(code))) <= 3,
                    "interior patch {i}: {:?}",
                    samples.patches
                );
                assert!(samples.patch_chroma[i].iter().all(|c| c.abs_diff(512) <= 2));
            }
        }
        drop(decoder);
        let report = sink.finish()?;
        assert_eq!(report.slots[0].submitted_from_decoder, 2);
        assert_eq!(report.slots[0].coded_size, Some((320, 180)));
        assert!(report.successful_presents > 0);
        Ok(())
    }

    #[test]
    fn invalid_hdr_geometry_fails_before_touching_the_driver() {
        for coded in [(641, 360), (4098, 2160), (3840, 2162), (0, 0)] {
            for codec in [nv::cudaVideoCodec::AV1, nv::cudaVideoCodec::HEVC] {
                assert!(
                    Decoder::create(
                        codec,
                        coded,
                        Output::Hdr(HdrOutput::Sdr),
                        None,
                        #[cfg(feature = "windows-capture")]
                        None,
                    )
                    .is_err()
                );
            }
        }
    }

    #[cfg(feature = "windows-capture")]
    #[test]
    fn presented_marker_patch_sampling_preserves_32_cells() {
        let (w, h, pitch) = (3840usize, 2160usize, 4096usize);
        let word = u32::from_be_bytes([0xa1, 0x01, 0x23, 0xa1 ^ 0x01 ^ 0x23 ^ 0x5a]);
        let max_sy = (15 * h) / 360;
        let max_sx = (511 * w) / 640;
        let mut staging = vec![128u8; pitch * max_sy + max_sx + 1];
        for y in 0..=max_sy {
            for cell in 0..32usize {
                let x0 = (cell * 16 * w) / 640;
                let x1 = ((cell + 1) * 16 * w) / 640;
                let v = if (word >> (31 - cell)) & 1 != 0 {
                    224
                } else {
                    32
                };
                for x in x0..x1.min(max_sx + 1) {
                    staging[y * pitch + x] = v;
                }
            }
        }
        let patch = sample_marker_patch_nearest(&staging, pitch, w, h);
        assert_eq!(patch.len(), 512 * 16);
        let mut samples = [0u8; 32];
        for (i, sample) in samples.iter_mut().enumerate() {
            *sample = patch[8 * 512 + i * 16 + 8];
        }
        assert_eq!(
            presentation::decode_checked_marker(&samples),
            Some((1, 0x0123))
        );
    }

    #[test]
    fn pitched_rows_are_cropped_to_the_region() {
        // Three rows of pitch 5; the last row is only as long as the region.
        let staging = [1, 2, 9, 9, 9, 3, 4, 9, 9, 9, 5, 6];
        assert_eq!(crop_rows(&staging, 5, 2, 3), vec![1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn invalid_geometry_fails_before_touching_the_driver() {
        let readback = LumaReadback {
            output: (640, 360),
            region: (512, 16),
        };
        assert!(Decoder::new((641, 360), readback).is_err());
        let oversized = LumaReadback {
            output: (640, 360),
            region: (641, 16),
        };
        assert!(Decoder::new((1280, 720), oversized).is_err());
    }
}
