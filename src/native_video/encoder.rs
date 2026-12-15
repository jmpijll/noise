//! Synchronous low-delay NVENC encoding. Create and use each session on its media worker.
mod flat_blocks;
mod nvenc;
mod rate;
pub use rate::{EncodedRate, cold_reference_kbps};
mod surface;

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use mini_cuda::CUstream;
use serde::Serialize;

/// Fixed for the lifetime of a hardware publication, including source changes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NativeCodec {
    Av1,
    Hevc,
    H264,
}

impl NativeCodec {
    pub const PREFERENCE: [Self; 3] = [Self::Av1, Self::Hevc, Self::H264];

    pub fn media(self) -> crate::rtc::media::Codec {
        use crate::rtc::media::Codec;
        match self {
            Self::Av1 => Codec::Av1,
            Self::Hevc => Codec::H265,
            Self::H264 => Codec::H264,
        }
    }

    fn access_unit(self, bytes: Vec<u8>) -> Bytes {
        // NVENC already emits Annex B for H.26x. An AV1 temporal delimiter
        // here would corrupt the start of the first NAL.
        match self {
            Self::Av1 => ensure_temporal_delimiter(bytes),
            Self::Hevc | Self::H264 => bytes,
        }.into()
    }
}

/// Probe each capture codec independently. Keep the primary context alive
/// across opens to avoid repeated driver startup, without occupying two
/// NVENC sessions at once. The desktop helper checks D3D11 first.
pub fn probe_capture_codecs() -> Result<(Vec<NativeCodec>, bool)> {
    let _primary = super::cuda::Primary::retain()?;
    let config = EncoderConfig {
        width: 640,
        height: 360,
        fps: 30,
        kbps: 1000,
        gop: 0,
    };
    probe_with(|codec, hdr| {
        let encoder = if hdr {
            Encoder::new_hdr_pq(config)?
        } else {
            Encoder::new_sdr(config, codec)?
        };
        Ok(encoder.supports_cuda_surface())
    })
}

fn probe_with(mut open: impl FnMut(NativeCodec, bool) -> Result<bool>) -> Result<(Vec<NativeCodec>, bool)> {
    let mut codecs = Vec::new();
    for codec in NativeCodec::PREFERENCE {
        match open(codec, false) {
            Ok(true) => codecs.push(codec),
            Ok(false) => eprintln!("{codec:?} lacks registered CUDA input"),
            Err(e) => eprintln!("{codec:?} NVENC unavailable: {e:#}"),
        }
    }
    if codecs.is_empty() {
        bail!("no supported NVENC capture codec");
    }
    let hdr = codecs.contains(&NativeCodec::Av1) && open(NativeCodec::Av1, true).unwrap_or(false);
    Ok((codecs, hdr))
}

/// How frame pixels reach NVENC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputPath {
    /// Reusable pitched CUDA device surface registered once with NVENC
    /// (`cuMemAllocPitch` + `nvEncRegisterResource(CUDADEVICEPTR)`).
    /// Supports both direct GPU rendering via [`Encoder::encode_surface`] and
    /// single-copy async DMA upload in [`Encoder::encode`].
    CudaSurface,
    /// Legacy NVENC-allocated input buffer (`nvEncCreateInputBuffer` +
    /// `nvEncLockInputBuffer` + host row copy + `nvEncUnlockInputBuffer`).
    NvencBuffer,
}

impl InputPath {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CudaSurface => "cuda_surface",
            Self::NvencBuffer => "nvenc_buffer",
        }
    }
}

/// NVENC performance/quality preset selected for a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EncoderPreset {
    P1,
    P2,
    P3,
    P4,
    P5,
}

impl EncoderPreset {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::P1 => "p1",
            Self::P2 => "p2",
            Self::P3 => "p3",
            Self::P4 => "p4",
            Self::P5 => "p5",
        }
    }
}

/// Wall-clock timing breakdown (in microseconds) of the most recent
/// [`Encoder::encode`] or [`Encoder::encode_surface`] call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct EncodeTiming {
    /// Time spent populating the input surface before NVENC submission
    /// (for [`Encoder::encode`]: host-to-device DMA enqueue or lock+copy+unlock;
    /// for [`Encoder::encode_surface`]: the caller's `fill` callback).
    pub upload_us: u64,
    /// Time spent mapping the registered resource (0 for [`InputPath::NvencBuffer`])
    /// and calling `nvEncEncodePicture`.
    pub submit_us: u64,
    /// Time spent in `nvEncLockBitstream` + packet copy + unlock + unmap
    /// (dominates hardware encode and bitstream readiness wait).
    pub bitstream_wait_us: u64,
    /// End-to-end duration of the encode call in microseconds.
    pub total_us: u64,
}

/// Stream format and initial rate-control settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncoderConfig {
    /// Even luma width in pixels.
    pub width: u32,
    /// Even luma height in pixels.
    pub height: u32,
    /// Nominal frame rate for rate control and the initial VBV credit.
    pub fps: u32,
    /// CBR target and peak rate in kbit/s.
    pub kbps: u32,
    /// Key-frame interval in frames; 0 means key frames only on request.
    pub gop: u32,
}

/// Surface layout and bitstream colorimetry negotiated for a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputFormat {
    /// 8-bit 4:2:0 semi-planar NV12, limited-range BT.709 (SDR).
    Nv12Bt709,
    /// 10-bit 4:2:0 semi-planar P010 (MSB-aligned little-endian `u16`),
    /// limited-range BT.2020 NCL + SMPTE ST 2084 PQ (HDR10).
    P010Bt2020Pq,
}

impl InputFormat {
    const fn bytes_per_sample(self) -> usize {
        match self {
            Self::Nv12Bt709 => 1,
            Self::P010Bt2020Pq => 2,
        }
    }

    const fn is_10bit(self) -> bool {
        matches!(self, Self::P010Bt2020Pq)
    }

    const fn quarter_resolution_rate_analysis(self) -> bool {
        self.is_10bit()
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Nv12Bt709 => "NV12",
            Self::P010Bt2020Pq => "P010",
        }
    }
}

impl EncoderConfig {
    /// Select the live HDR GOP; independently decodable pictures remain
    /// available on demand for late join and loss recovery.
    pub fn with_live_hdr_gop(mut self) -> Result<Self> {
        if HdrPrecision::configured()? != HdrPrecision::Off
            && surface::input_preference_from_env()? != surface::InputPathPreference::NvencBuffer
        {
            self.gop = self.fps;
        }
        Ok(self)
    }

    fn validate(&self) -> Result<()> {
        if self.width == 0 || self.height == 0 || self.width > 4096 || self.height > 2160 {
            bail!("unsupported encoder size {}x{}", self.width, self.height);
        }
        if !self.width.is_multiple_of(2) || !self.height.is_multiple_of(2) {
            bail!(
                "4:2:0 input needs an even size, got {}x{}",
                self.width,
                self.height
            );
        }
        if self.fps == 0 {
            bail!("encoder fps must be nonzero");
        }
        if self.kbps == 0 {
            bail!("encoder kbps must be nonzero");
        }
        // Bits per second must fit NVENC's u32 rate fields.
        if u64::from(self.kbps) * 1000 > u64::from(u32::MAX) {
            bail!("encoder kbps {} exceeds the NVENC rate range", self.kbps);
        }
        Ok(())
    }

    /// Packed NV12 size in bytes: a full 8-bit luma plane plus one
    /// interleaved half-height chroma plane (`width * height * 3 / 2`).
    pub fn nv12_len(&self) -> usize {
        let luma = self.width as usize * self.height as usize;
        luma + luma / 2
    }

    /// Packed P010 size in bytes: a full 16-bit (MSB-aligned 10-bit) luma
    /// plane plus one interleaved half-height chroma plane (`width * height * 3`).
    pub fn p010_len(&self) -> usize {
        self.nv12_len() * 2
    }

    fn input_len(&self, format: InputFormat) -> usize {
        self.nv12_len() * format.bytes_per_sample()
    }

    /// CBR rate in bit/s.
    fn bitrate(&self) -> u32 {
        self.kbps * 1000
    }

    /// One frame of VBV credit in bits. This matches FFmpeg's
    /// `-bufsize {kbps.div_ceil(fps)}k`.
    fn vbv_bits(&self) -> u32 {
        self.kbps.div_ceil(self.fps).saturating_mul(1000)
    }
}

/// A thread-affine NVENC session. All driver calls complete before the
/// packed input frame can be reused.
pub struct Encoder {
    config: EncoderConfig,
    format: InputFormat,
    session: nvenc::Session,
    last_keyframe: bool,
    hdr_precision_fallback: Option<String>,
}

/// HDR P010 rate allocation on the registered CUDA surface. SourceFidelity
/// reserves additional precision for broad uniform colours at the cost of texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HdrBlockProfile {
    Balanced,
    SourceFidelity,
}

impl HdrBlockProfile {
    fn texture_offset(self) -> u32 {
        match self {
            Self::Balanced => 0,
            Self::SourceFidelity => 32,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HdrPrecision {
    Auto,
    Off,
    Required(HdrBlockProfile),
}

impl HdrPrecision {
    fn configured() -> Result<Self> {
        match std::env::var("NOISE_HDR_FLAT_BLOCKS").as_deref() {
            Err(std::env::VarError::NotPresent) | Ok("auto") => Ok(Self::Auto),
            Ok("0") => Ok(Self::Off),
            Ok("1") => Ok(Self::Required(HdrBlockProfile::Balanced)),
            Ok("source-fidelity") => Ok(Self::Required(HdrBlockProfile::SourceFidelity)),
            _ => bail!("NOISE_HDR_FLAT_BLOCKS must be auto, 0, 1, or source-fidelity"),
        }
    }
}

impl Encoder {
    /// Open an 8-bit NV12 BT.709 (limited-range SDR) AV1 Main session.
    pub fn new(config: EncoderConfig) -> Result<Self> {
        Self::new_sdr(config, NativeCodec::Av1)
    }

    pub fn new_sdr(config: EncoderConfig, codec: NativeCodec) -> Result<Self> {
        Self::open(config, codec, InputFormat::Nv12Bt709, HdrPrecision::Off)
    }

    /// Open a 10-bit P010 BT.2020 NCL + SMPTE ST 2084 PQ (limited-range HDR)
    /// AV1 Main session.
    pub fn new_hdr_pq(config: EncoderConfig) -> Result<Self> {
        Self::open(
            config,
            NativeCodec::Av1,
            InputFormat::P010Bt2020Pq,
            HdrPrecision::configured()?,
        )
    }

    /// Require a specific hardware allocation profile. An unsupported input path
    /// or an explicit preset incompatible with the requested profile is an error.
    pub fn new_hdr_pq_with_profile(
        config: EncoderConfig,
        profile: HdrBlockProfile,
    ) -> Result<Self> {
        Self::open(
            config,
            NativeCodec::Av1,
            InputFormat::P010Bt2020Pq,
            HdrPrecision::Required(profile),
        )
    }

    fn open(config: EncoderConfig, codec: NativeCodec, format: InputFormat, mode: HdrPrecision) -> Result<Self> {
        config.validate()?;
        let input_pref = surface::input_preference_from_env()?;
        let (session, hdr_precision_fallback) = open_with_hdr_policy(mode, input_pref, |input, profile| {
            let preset = surface::preset_from_env(&config, profile.is_some())
                .map_err(nvenc::OpenError::Fatal)?;
            if profile == Some(HdrBlockProfile::SourceFidelity) && preset != EncoderPreset::P4 {
                return Err(nvenc::OpenError::Fatal(anyhow::anyhow!(
                    "HDR source-fidelity requires NVENC P4; remove the conflicting NOISE_NVENC_PRESET override"
                )));
            }
            nvenc::Session::open(&config, codec, format, input, preset, profile)
        })?;
        Ok(Self {
            config,
            format,
            session,
            last_keyframe: false,
            hdr_precision_fallback,
        })
    }

    /// Expected packed input frame size in bytes (`nv12_len` for SDR,
    /// `p010_len` for HDR PQ).
    pub fn input_len(&self) -> usize {
        self.config.input_len(self.format)
    }

    /// Active NVENC input path for this session.
    pub fn input_path(&self) -> InputPath {
        self.session.input_path()
    }

    /// Driver-reported lower bounds for this codec, or the 4:2:0 minimum
    /// when unavailable. The final encoded dimensions must also be even.
    pub fn minimum_size(&self) -> (u32, u32) {
        self.session.minimum_size
    }

    /// Active NVENC preset for this session.
    pub fn preset(&self) -> EncoderPreset {
        self.session.preset()
    }

    /// Whether flat P010 superblocks receive additional precision.
    pub fn uses_hdr_flat_blocks(&self) -> bool {
        self.session.precise_hdr()
    }

    /// Active AV1 block allocation. A regular rate-control session returns None.
    pub fn hdr_block_profile(&self) -> Option<HdrBlockProfile> {
        self.session.hdr_block_profile()
    }

    /// Reason this HDR session fell back to regular NVENC rate control.
    pub fn hdr_precision_fallback_reason(&self) -> Option<&str> {
        self.hdr_precision_fallback.as_deref()
    }

    /// Recommended first-IDR target on a newly active connection. Later
    /// pictures use the live grant. Precision HDR has a larger VBV.
    pub fn cold_start_kbps(&self, grant: u32) -> u32 {
        let nominal: u32 = if self.uses_hdr_flat_blocks() {
            10_000
        } else {
            25_000
        };
        grant.min((nominal.saturating_mul(self.config.fps) / 120).max(1))
    }

    /// Whether this configuration uses NVENC's quarter-resolution first pass.
    pub fn quarter_resolution_rate_analysis(&self) -> bool {
        self.format.quarter_resolution_rate_analysis()
    }

    /// Whether [`Self::encode_surface`] is available on this session.
    pub fn supports_cuda_surface(&self) -> bool {
        self.input_path() == InputPath::CudaSurface
    }

    /// Row stride in bytes of the registered pitched CUDA surface when
    /// [`Self::input_path`] is [`InputPath::CudaSurface`].
    pub fn cuda_surface_pitch(&self) -> Option<usize> {
        self.session.cuda_surface_pitch()
    }

    /// Dedicated NVENC IO CUDA stream bound via `nvEncSetIOCudaStreams`, if
    /// active. Work enqueued on either this stream or the legacy default
    /// stream (`NULL`) inside [`Self::encode_surface`] is ordered before NVENC
    /// reads the surface; using this stream avoids cross-session default-stream
    /// serialization when multiple publishers share one process.
    pub fn cuda_stream(&self) -> Option<CUstream> {
        self.session.cuda_stream()
    }

    /// If `auto` input selection fell back from [`InputPath::CudaSurface`] to
    /// [`InputPath::NvencBuffer`], returns the registration error detail.
    pub fn cuda_surface_fallback_reason(&self) -> Option<&str> {
        self.session.cuda_fallback_reason()
    }

    /// Wall-clock timing breakdown of the most recent encode call.
    pub fn last_timing(&self) -> EncodeTiming {
        self.session.last_timing()
    }

    pub fn last_keyframe(&self) -> bool {
        self.last_keyframe
    }

    /// Run `f` with this session's CUDA primary context pushed current on the
    /// calling thread (popped on exit, including on error or unwind).
    ///
    /// Use this to construct or release GPU compositor allocations under the
    /// same CUDA context that owns the encoder's registered input surface.
    pub fn with_context<T, F>(&self, f: F) -> Result<T>
    where
        F: FnOnce() -> Result<T>,
    {
        self.session.with_context(f)
    }

    /// Apply a changed server allocation before encoding the next picture.
    pub fn set_bitrate(&mut self, kbps: u32) -> Result<()> {
        if self.config.kbps != kbps {
            let next = EncoderConfig {
                kbps,
                ..self.config
            };
            next.validate()?;
            self.session.configure(&next, true)?;
            self.config = next;
        }
        Ok(())
    }

    /// Encode one packed frame matching this session's input format
    /// (`NV12` for [`Self::new`], little-endian `P010` for [`Self::new_hdr_pq`]).
    pub fn encode(&mut self, frame: &[u8], force_keyframe: bool) -> Result<Bytes> {
        let expected = self.input_len();
        if frame.len() != expected {
            bail!(
                "{} input size {} does not match expected {} bytes for {}x{}",
                self.format.name(),
                frame.len(),
                expected,
                self.config.width,
                self.config.height
            );
        }
        let (bytes, keyframe) = self.session.encode(frame, force_keyframe)?;
        self.last_keyframe = keyframe;
        Ok(self.session.codec.access_unit(bytes))
    }

    /// Populate this session's registered pitched CUDA surface directly on the
    /// GPU via `fill(device_ptr, pitch_bytes)`, then synchronously encode one
    /// frame.
    ///
    /// - The encoder's CUDA primary context is current while `fill` runs and
    ///   popped before returning.
    /// - `device_ptr` points to a writable `height * 3 / 2` row surface
    ///   (`height` luma rows followed by `height / 2` interleaved UV rows at
    ///   byte offset `pitch_bytes * height`) with `pitch_bytes % 256 == 0`.
    /// - The surface is only writable during `fill` (before NVENC maps it); do
    ///   not retain `device_ptr` across calls or write outside `fill`.
    /// - Work enqueued on either [`Self::cuda_stream`] or the legacy default
    ///   stream (`NULL`) is ordered before NVENC reads the surface; if `fill`
    ///   uses a separate non-blocking stream, it must synchronize before
    ///   returning.
    /// - Returns an error without encoding if [`Self::supports_cuda_surface`]
    ///   is `false` (caller can fall back to [`Self::encode`]).
    pub fn encode_surface<F>(&mut self, force_keyframe: bool, fill: F) -> Result<Bytes>
    where
        F: FnOnce(u64, usize) -> Result<()>,
    {
        let (bytes, keyframe) = self.session.encode_surface(force_keyframe, fill)?;
        self.last_keyframe = keyframe;
        Ok(self.session.codec.access_unit(bytes))
    }
}

fn open_with_hdr_policy<S, F>(
    mode: HdrPrecision,
    input_pref: surface::InputPathPreference,
    mut open: F,
) -> Result<(S, Option<String>)>
where
    F: FnMut(
        surface::InputPathPreference,
        Option<HdrBlockProfile>,
    ) -> std::result::Result<S, nvenc::OpenError>,
{
    use surface::InputPathPreference::{CudaSurface, NvencBuffer};
    match (mode, input_pref) {
        (HdrPrecision::Off, _) => Ok((open(input_pref, None).map_err(nvenc::OpenError::into_error)?, None)),
        (HdrPrecision::Required(_), NvencBuffer) => {
            bail!("HDR precision requires a registered CUDA surface")
        }
        (HdrPrecision::Required(profile), _) => Ok((
            open(CudaSurface, Some(profile)).map_err(nvenc::OpenError::into_error)?,
            None,
        )),
        (HdrPrecision::Auto, NvencBuffer) => Ok((
            open(NvencBuffer, None).map_err(nvenc::OpenError::into_error)?,
            Some("NVENC host input explicitly selected".to_owned()),
        )),
        (HdrPrecision::Auto, _) => match open(CudaSurface, Some(HdrBlockProfile::Balanced)) {
            Ok(session) => Ok((session, None)),
            // Do not re-probe CUDA/NVENC on a fundamental driver or capability failure.
            Err(nvenc::OpenError::Fatal(error)) => Err(error),
            Err(nvenc::OpenError::HdrPrecision(error)) => {
                let reason = format!("{error:#}");
                let fallback = open(input_pref, None)
                    .map_err(nvenc::OpenError::into_error)
                    .with_context(|| {
                        format!("HDR precision initialization also failed: {reason}")
                    })?;
                Ok((fallback, Some(reason)))
            }
        },
    }
}

const TEMPORAL_DELIMITER: [u8; 2] = [0x12, 0x00];

fn ensure_temporal_delimiter(mut packet: Vec<u8>) -> Vec<u8> {
    let starts_with_td = packet
        .first()
        .is_some_and(|header| (header >> 3) & 0x0f == 2);
    if !starts_with_td {
        packet.splice(0..0, TEMPORAL_DELIMITER);
    }
    packet
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_probe_keeps_h26x_on_missing_av1_and_never_advertises_unusable_surfaces() {
        use NativeCodec::{Av1, H264, Hevc};
        for hevc in [true, false] {
            let (available, hdr) = probe_with(|codec, hdr| {
                assert!(!hdr);
                match codec {
                    Av1 => bail!("AV1 unavailable"),
                    Hevc => Ok(hevc),
                    H264 => Ok(true),
                }
            }).unwrap();
            assert_eq!(available, if hevc { vec![Hevc, H264] } else { vec![H264] });
            assert!(!hdr);
        }
        assert!(probe_with(|_, _| Ok(false)).is_err());
        let (all, hdr) = probe_with(|_, hdr| Ok(!hdr)).unwrap();
        assert_eq!(all, NativeCodec::PREFERENCE);
        assert!(!hdr);
    }

    fn config() -> EncoderConfig {
        EncoderConfig {
            width: 640,
            height: 360,
            fps: 30,
            kbps: 1000,
            gop: 4,
        }
    }

    #[test]
    fn validates_dimensions_and_rates() {
        assert!(config().validate().is_ok());
        assert!(
            EncoderConfig {
                width: 641,
                ..config()
            }
            .validate()
            .is_err()
        );
        assert!(
            EncoderConfig {
                height: 0,
                ..config()
            }
            .validate()
            .is_err()
        );
        assert!(EncoderConfig { fps: 0, ..config() }.validate().is_err());
        assert!(
            EncoderConfig {
                kbps: 0,
                ..config()
            }
            .validate()
            .is_err()
        );
        assert!(
            EncoderConfig {
                kbps: u32::MAX / 100,
                ..config()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn matches_ffmpeg_rate_control_sizes() {
        let config = config();
        assert_eq!(config.nv12_len(), 640 * 360 * 3 / 2);
        assert_eq!(config.p010_len(), 640 * 360 * 3);
        assert_eq!(config.input_len(InputFormat::Nv12Bt709), config.nv12_len());
        assert_eq!(
            config.input_len(InputFormat::P010Bt2020Pq),
            config.p010_len()
        );
        let uhd = EncoderConfig {
            width: 3840,
            height: 2160,
            ..config
        };
        assert_eq!(uhd.nv12_len(), 3840 * 2160 * 3 / 2);
        assert_eq!(uhd.p010_len(), 3840 * 2160 * 3);
        assert_eq!(config.bitrate(), 1_000_000);
        // FFmpeg rendition path: `-bufsize 34k` at 1000 kbit/s and 30 fps.
        assert_eq!(config.vbv_bits(), 34_000);
    }

    #[test]
    fn hdr_auto_falls_back_only_on_precision_setup_errors_not_driver_failures() {
        use surface::InputPathPreference::{Auto, CudaSurface, NvencBuffer};

        // Fundamental driver/codec errors must fail immediately on the first attempt.
        let mut calls = Vec::new();
        let err = open_with_hdr_policy::<&'static str, _>(HdrPrecision::Auto, Auto, |input, profile| {
            calls.push((input, profile));
            Err(nvenc::OpenError::Fatal(anyhow::anyhow!("no CUDA driver")))
        })
        .unwrap_err();
        assert_eq!(calls, vec![(CudaSurface, Some(HdrBlockProfile::Balanced))]);
        assert_eq!(format!("{err:#}"), "no CUDA driver");

        // HDR-precision-specific errors fall back once to standard NVENC rate control.
        let mut calls = Vec::new();
        let (session, fallback) =
            open_with_hdr_policy::<&'static str, _>(HdrPrecision::Auto, Auto, |input, profile| {
                calls.push((input, profile));
                if profile.is_some() {
                    Err(nvenc::OpenError::HdrPrecision(anyhow::anyhow!(
                        "flat-block PTX unsupported"
                    )))
                } else {
                    Ok("regular-hdr")
                }
            })
            .unwrap();
        assert_eq!(
            calls,
            vec![(CudaSurface, Some(HdrBlockProfile::Balanced)), (Auto, None)]
        );
        assert_eq!(session, "regular-hdr");
        assert_eq!(fallback.as_deref(), Some("flat-block PTX unsupported"));

        // Explicit Required precision never silently falls back.
        let mut calls = Vec::new();
        let err = open_with_hdr_policy::<&'static str, _>(
            HdrPrecision::Required(HdrBlockProfile::Balanced),
            Auto,
            |input, profile| {
                calls.push((input, profile));
                Err(nvenc::OpenError::HdrPrecision(anyhow::anyhow!(
                    "qp delta map rejected"
                )))
            },
        )
        .unwrap_err();
        assert_eq!(calls, vec![(CudaSurface, Some(HdrBlockProfile::Balanced))]);
        assert!(format!("{err:#}").contains("qp delta map rejected"));

        // Explicit NvencBuffer in Auto mode skips precision setup and records why.
        let mut calls = Vec::new();
        let (session, fallback) = open_with_hdr_policy::<&'static str, _>(
            HdrPrecision::Auto,
            NvencBuffer,
            |input, profile| {
                calls.push((input, profile));
                Ok("host-hdr")
            },
        )
        .unwrap();
        assert_eq!(calls, vec![(NvencBuffer, None)]);
        assert_eq!(session, "host-hdr");
        assert_eq!(
            fallback.as_deref(),
            Some("NVENC host input explicitly selected")
        );
    }

    #[test]
    fn adds_a_temporal_delimiter_only_when_missing() {
        // Sequence header OBU (type 1) without a delimiter.
        assert_eq!(
            ensure_temporal_delimiter(vec![0x0a, 0x01, 0x00]),
            vec![0x12, 0x00, 0x0a, 0x01, 0x00]
        );
        let with_td = vec![0x12, 0x00, 0x32, 0x01, 0x00];
        assert_eq!(ensure_temporal_delimiter(with_td.clone()), with_td);
        assert_eq!(
            ensure_temporal_delimiter(Vec::new()),
            TEMPORAL_DELIMITER.to_vec()
        );
    }

    #[test]
    fn annex_b_access_units_keep_their_start_codes() {
        for codec in [NativeCodec::H264, NativeCodec::Hevc] {
            let frame = [0, 0, 0, 1, 0x67, 1, 2, 3];
            assert_eq!(codec.access_unit(frame.to_vec()).as_ref(), frame);
        }
    }

    /// Synthetic NV12 only. Decode from the forced IDR with no earlier
    /// parameter sets, as a late viewer would.
    #[test]
    #[ignore = "requires H.264 and HEVC NVENC, plus ffmpeg"]
    fn native_h26x_reconfigures_and_decodes_from_late_idr() -> Result<()> {
        use std::{io::Write, process::{Command, Stdio}};
        let config = EncoderConfig { gop: 0, ..config() };
        for codec in [NativeCodec::Hevc, NativeCodec::H264] {
            let mut encoder = Encoder::new_sdr(config, codec)?;
            assert!(encoder.supports_cuda_surface());
            let mut frame = vec![128; config.nv12_len()];
            let mut segment = Vec::new();
            for index in 0..10 {
                if index == 2 { encoder.set_bitrate(600)?; }
                if index == 7 { encoder.set_bitrate(1000)?; }
                frame[..640 * 360].fill(32 + index * 16);
                let bytes = encoder.encode(&frame, index == 4)?;
                assert!(bytes.starts_with(&[0, 0, 0, 1]) || bytes.starts_with(&[0, 0, 1]));
                assert_eq!(encoder.last_keyframe(), matches!(index, 0 | 4));
                if index >= 4 { segment.extend_from_slice(&bytes); }
            }
            let format = if codec == NativeCodec::H264 { "h264" } else { "hevc" };
            let mut decoder = Command::new("ffmpeg")
                .args(["-hide_banner", "-loglevel", "error", "-xerror", "-threads", "1",
                    "-f", format, "-i", "pipe:0", "-f", "framehash", "pipe:1"])
                .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
            decoder.stdin.take().unwrap().write_all(&segment)?;
            let output = decoder.wait_with_output()?;
            assert!(output.status.success(), "{format} decode failed");
            let hashes = String::from_utf8(output.stdout)?;
            assert_eq!(hashes.lines().filter(|l| !l.starts_with('#')).count(), 6, "{format}");
        }
        Ok(())
    }

    /// Real hardware round trip. Opt-in: `NOISE_NVENC_SMOKE=1 cargo test
    /// native_video::encoder -- --ignored`.
    #[test]
    #[ignore = "needs an NVIDIA GPU with AV1 NVENC"]
    fn encodes_one_temporal_unit_per_frame_with_on_demand_idr() {
        if std::env::var_os("NOISE_NVENC_SMOKE").is_none() {
            return;
        }
        let config = EncoderConfig { gop: 0, ..config() };
        let mut encoder = Encoder::new(config).expect("NVENC AV1 session");
        let mut frame = vec![16u8; config.nv12_len()];
        frame[config.width as usize * config.height as usize..].fill(128);
        let mut keyframes = Vec::new();
        for index in 0..8u8 {
            if index == 3 {
                encoder
                    .set_bitrate(500)
                    .expect("lower the rate on the same encoder");
            }
            if index == 6 {
                encoder
                    .set_bitrate(config.kbps)
                    .expect("restore requested rate");
            }
            frame[usize::from(index) * 1000] = 235;
            let packet = encoder.encode(&frame, index == 5).expect("encode");
            assert_eq!(
                &packet[..2],
                &TEMPORAL_DELIMITER,
                "frame {index} starts with a temporal delimiter"
            );
            keyframes.push(encoder.last_keyframe());
        }
        assert_eq!(
            keyframes,
            [true, false, false, false, false, true, false, false]
        );
        assert!(encoder.encode(&frame[1..], false).is_err());
    }

    /// Real 10-bit P010 BT.2020 PQ hardware round trip. Opt-in:
    /// `NOISE_NVENC_SMOKE=1 cargo test native_video::encoder -- --ignored`.
    #[test]
    #[ignore = "needs an NVIDIA GPU with 10-bit AV1 NVENC"]
    fn encodes_hdr_pq_10bit_bt2020_with_on_demand_idr() {
        if std::env::var_os("NOISE_NVENC_SMOKE").is_none() {
            return;
        }
        let config = EncoderConfig { gop: 0, ..config() };
        let mut encoder = Encoder::new_hdr_pq(config).expect("NVENC 10-bit HDR PQ AV1 session");
        assert_eq!(encoder.input_len(), config.p010_len());
        let y_bytes = config.width as usize * config.height as usize * 2;
        let mut frame = vec![0u8; config.p010_len()];
        let y_sample = (573u16 << 6).to_le_bytes();
        let uv_sample = (512u16 << 6).to_le_bytes();
        for px in frame[..y_bytes].chunks_exact_mut(2) {
            px.copy_from_slice(&y_sample);
        }
        for px in frame[y_bytes..].chunks_exact_mut(2) {
            px.copy_from_slice(&uv_sample);
        }
        let mut keyframes = Vec::new();
        for index in 0..8u8 {
            if index == 3 {
                encoder
                    .set_bitrate(500)
                    .expect("lower HDR rate on the same encoder");
            }
            if index == 6 {
                encoder
                    .set_bitrate(config.kbps)
                    .expect("restore requested HDR rate");
            }
            let hi = (723u16 << 6).to_le_bytes();
            let offset = usize::from(index) * 2000;
            frame[offset..offset + 2].copy_from_slice(&hi);
            let packet = encoder.encode(&frame, index == 5).expect("encode HDR PQ");
            assert_eq!(
                &packet[..2],
                &TEMPORAL_DELIMITER,
                "HDR frame {index} starts with a temporal delimiter"
            );
            let is_key = encoder.last_keyframe();
            keyframes.push(is_key);
            if is_key {
                let seq = crate::av1::SequenceHeader::find(&packet)
                    .expect("keyframe carries sequence header")
                    .expect("valid AV1 sequence header");
                assert_eq!(seq.profile, 0);
                assert_eq!(seq.bit_depth, 10);
                assert_eq!(
                    (
                        seq.color_primaries,
                        seq.transfer_characteristics,
                        seq.matrix_coefficients,
                        seq.full_range,
                    ),
                    (9, 16, 9, false)
                );
                assert!(seq.subsampling_x && seq.subsampling_y && !seq.mono_chrome);
            }
        }
        assert_eq!(
            keyframes,
            [true, false, false, false, false, true, false, false]
        );
        // An NV12-sized buffer must be rejected on a P010 session.
        assert!(encoder.encode(&frame[..config.nv12_len()], false).is_err());
    }

    /// Real CUDA registered-surface + `with_context` + `encode_surface` round
    /// trip. Opt-in: `NOISE_NVENC_SMOKE=1 cargo test native_video::encoder -- --ignored`.
    #[test]
    #[ignore = "needs an NVIDIA GPU with 10-bit AV1 NVENC"]
    fn encodes_hdr_pq_via_registered_cuda_surface() {
        if std::env::var_os("NOISE_NVENC_SMOKE").is_none() {
            return;
        }
        let config = EncoderConfig { gop: 0, ..config() };
        let mut encoder = Encoder::new_hdr_pq(config).expect("NVENC 10-bit HDR PQ AV1 session");
        assert_eq!(encoder.input_path(), InputPath::CudaSurface);
        assert!(encoder.supports_cuda_surface());
        let pitch = encoder
            .cuda_surface_pitch()
            .expect("registered CUDA surface pitch");
        assert!(pitch >= config.width as usize * 2);
        assert!(pitch.is_multiple_of(256));

        let api = mini_cuda::require_driver().expect("CUDA driver");
        let stream = encoder.cuda_stream().unwrap_or(std::ptr::null_mut());
        // Verify `with_context` binds a valid current context.
        encoder
            .with_context(|| {
                let mut current = std::ptr::null_mut();
                let res = unsafe { (api.cuCtxGetCurrent)(&mut current) };
                assert_eq!(res, mini_cuda::CUresult::CUDA_SUCCESS);
                assert!(!current.is_null());
                Ok(())
            })
            .expect("with_context");

        // A failing fill must return Err without advancing or corrupting the session.
        let fill_err = encoder.encode_surface(false, |_dptr, _pitch| {
            anyhow::bail!("simulated compositor error")
        });
        assert!(fill_err.is_err());

        let total_rows = config.height as usize * 3 / 2;
        for index in 0..4u8 {
            let packet = encoder
                .encode_surface(index == 2, |dptr, surface_pitch| {
                    assert_eq!(surface_pitch, pitch);
                    let res = unsafe {
                        (api.cuMemsetD8Async)(dptr, 0x80, surface_pitch * total_rows, stream)
                    };
                    assert_eq!(res, mini_cuda::CUresult::CUDA_SUCCESS);
                    Ok(())
                })
                .expect("encode_surface");
            assert_eq!(&packet[..2], &TEMPORAL_DELIMITER);
            assert_eq!(encoder.last_keyframe(), index == 0 || index == 2);
            assert!(encoder.last_timing().total_us > 0);
        }
    }
}
