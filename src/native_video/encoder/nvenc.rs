//! The NVENC session behind [`super::Encoder`]. All `unsafe` FFI for the
//! encoder lives here and in [`super::surface`].
//!
//! The session uses the CUDA primary context of device 0, bound to the
//! worker thread, one bitstream buffer, and either:
//! - a reusable pitched CUDA device surface registered once with NVENC
//!   (`CUDADEVICEPTR`), supporting direct GPU rendering via `encode_surface`
//!   and single-copy async DMA upload for packed CPU frames, or
//! - a legacy NVENC-allocated input buffer (`nvEncCreateInputBuffer`) used via
//!   lock/copy/unlock.
//!
//! All encoding is synchronous: fill/upload input, submit, lock the bitstream
//! (blocks until the frame is done), copy it out, unlock/unmap.
//! The handles are valid until `Drop`, which runs on the same worker thread.
//! Struct layouts come from `mini-nvcodec` (SDK 13.1). Every struct's
//! `version` uses the API rung negotiated at session open.

use std::ffi::CStr;
use std::os::raw::{c_int, c_void};
use std::ptr;
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail, ensure};
use mini_cuda::CUstream;
use mini_nvcodec::guids::{
    NV_ENC_AV1_PROFILE_MAIN_GUID, NV_ENC_CODEC_AV1_GUID, NV_ENC_CODEC_H264_GUID,
    NV_ENC_CODEC_HEVC_GUID, NV_ENC_H264_PROFILE_HIGH_GUID, NV_ENC_HEVC_PROFILE_MAIN_GUID,
};
use mini_nvcodec::nvenc_sys::*;
use mini_nvcodec::{API_VERSION_LADDER, NvencApi, NvencApiVersion, NvencStatusCode};

use super::super::cuda::{Primary, startup_stage};
use super::surface::{self, CudaInput, InputPathPreference, MappedInput};
use super::{EncodeTiming, EncoderConfig, EncoderPreset, HdrBlockProfile, InputFormat, InputPath, NativeCodec};

impl NativeCodec {
    fn guid(self) -> GUID {
        match self {
            Self::Av1 => NV_ENC_CODEC_AV1_GUID,
            Self::Hevc => NV_ENC_CODEC_HEVC_GUID,
            Self::H264 => NV_ENC_CODEC_H264_GUID,
        }
    }
}

enum InputBackend {
    None,
    Cuda(CudaInput),
    NvencBuffer {
        buffer: NV_ENC_INPUT_PTR,
        /// Row pitch in bytes of the locked input buffer, needed by `nvEncEncodePicture`.
        pitch: u32,
    },
}

/// Distinguishes fundamental driver/device/codec open failures from
/// HDR-precision-specific setup failures where falling back to standard
/// NVENC rate control can succeed.
pub(super) enum OpenError {
    Fatal(anyhow::Error),
    HdrPrecision(anyhow::Error),
}

impl OpenError {
    pub(super) fn into_error(self) -> anyhow::Error {
        match self {
            Self::Fatal(err) | Self::HdrPrecision(err) => err,
        }
    }
}

pub(super) struct Session {
    pub(super) codec: NativeCodec,
    pub(super) minimum_size: (u32, u32),
    // Function pointers from the exact API version accepted by this session.
    api: Box<NV_ENCODE_API_FUNCTION_LIST>,
    primary: Primary,
    rung: NvencApiVersion,
    preset: EncoderPreset,
    encoder: *mut c_void,
    input: InputBackend,
    cuda_fallback_reason: Option<String>,
    output: NV_ENC_OUTPUT_PTR,
    format: InputFormat,
    precise_hdr: bool,
    width: u32,
    height: u32,
    flat_blocks: Option<super::flat_blocks::FlatBlocks>,
    frame_index: u32,
    last_timing: EncodeTiming,
}

impl Session {
    pub(super) fn open(
        config: &EncoderConfig,
        codec: NativeCodec,
        format: InputFormat,
        input_pref: InputPathPreference,
        preset: EncoderPreset,
        profile: Option<HdrBlockProfile>,
    ) -> std::result::Result<Session, OpenError> {
        let precise_hdr = profile.is_some();
        let primary = Primary::retain().map_err(OpenError::Fatal)?;
        let (encoder, rung, api) = {
            startup_stage("cuda_enter");
            let _current = primary.enter().map_err(OpenError::Fatal)?;
            startup_stage("nvenc_load");
            let nvenc = mini_nvcodec::require_nvenc().map_err(|e| OpenError::Fatal(e.into()))?;
            startup_stage("nvenc_session");
            open_session(nvenc, primary.handle.cast()).map_err(OpenError::Fatal)?
        };
        // From here on, `Drop` cleans up whatever has been created.
        let mut session = Session {
            codec,
            minimum_size: (2, 2),
            api,
            primary,
            rung,
            preset,
            encoder,
            input: InputBackend::None,
            cuda_fallback_reason: None,
            output: ptr::null_mut(),
            format,
            width: config.width,
            height: config.height,
            precise_hdr,
            flat_blocks: None,
            frame_index: 0,
            last_timing: EncodeTiming::default(),
        };
        startup_stage("nvenc_caps");
        let _current = session.primary.enter().map_err(OpenError::Fatal)?;
        session.require_codec().map_err(OpenError::Fatal)?;
        session.check_caps(config).map_err(OpenError::Fatal)?;
        let stage_err = if precise_hdr {
            OpenError::HdrPrecision
        } else {
            OpenError::Fatal
        };
        startup_stage("nvenc_configure");
        session.configure(config, false).map_err(stage_err)?;
        startup_stage("nvenc_buffers");
        session.create_buffers(input_pref).map_err(stage_err)?;
        if let Some(profile) = profile {
            if !matches!(session.input, InputBackend::Cuda(_)) {
                return Err(OpenError::HdrPrecision(anyhow!(
                    "HDR precision allocation requires a registered CUDA input surface"
                )));
            }
            session.flat_blocks = Some(
                super::flat_blocks::FlatBlocks::new(
                    session.primary.api,
                    config.width,
                    config.height,
                    profile,
                )
                .map_err(OpenError::HdrPrecision)?,
            );
        }
        Ok(session)
    }

    pub(super) fn hdr_block_profile(&self) -> Option<HdrBlockProfile> {
        self.flat_blocks.as_ref().map(|blocks| blocks.profile)
    }

    pub(super) fn input_path(&self) -> InputPath {
        match self.input {
            InputBackend::Cuda(_) => InputPath::CudaSurface,
            InputBackend::NvencBuffer { .. } | InputBackend::None => InputPath::NvencBuffer,
        }
    }

    pub(super) fn preset(&self) -> EncoderPreset {
        self.preset
    }

    pub(super) fn last_timing(&self) -> EncodeTiming {
        self.last_timing
    }

    pub(super) fn cuda_surface_pitch(&self) -> Option<usize> {
        match &self.input {
            InputBackend::Cuda(cuda) => Some(cuda.pitch()),
            InputBackend::NvencBuffer { .. } | InputBackend::None => None,
        }
    }

    pub(super) fn cuda_stream(&self) -> Option<CUstream> {
        match &self.input {
            InputBackend::Cuda(cuda) => {
                let stream = cuda.stream();
                (!stream.is_null()).then_some(stream)
            }
            InputBackend::NvencBuffer { .. } | InputBackend::None => None,
        }
    }

    pub(super) fn cuda_fallback_reason(&self) -> Option<&str> {
        self.cuda_fallback_reason.as_deref()
    }

    pub(super) fn with_context<T, F>(&self, f: F) -> Result<T>
    where
        F: FnOnce() -> Result<T>,
    {
        let _current = self.primary.enter()?;
        f()
    }

    pub(super) fn precise_hdr(&self) -> bool {
        self.precise_hdr
    }

    pub(super) fn configure(&mut self, config: &EncoderConfig, running: bool) -> Result<()> {
        let _current = self.primary.enter()?;
        let tuning = NV_ENC_TUNING_INFO::ULTRA_LOW_LATENCY;
        let preset_guid = surface::preset_guid(self.preset);

        // SAFETY: zero is valid for these C structs; versions set below.
        let mut preset: Box<NV_ENC_PRESET_CONFIG> = Box::new(unsafe { std::mem::zeroed() });
        preset.version = self.rung.preset_config_ver();
        preset.presetCfg.version = self.rung.config_ver();
        // SAFETY: valid session and an initialized, versioned out-struct.
        let status = unsafe {
            self.api
                .nvEncGetEncodePresetConfigEx
                .context("driver lacks nvEncGetEncodePresetConfigEx")?(
                self.encoder,
                self.codec.guid(),
                preset_guid,
                tuning,
                &mut *preset,
            )
        };
        self.check(status, "nvEncGetEncodePresetConfigEx")?;

        let mut encode_config: Box<NV_ENC_CONFIG> = Box::new(preset.presetCfg);
        apply_config(&mut encode_config, config, self.codec, self.format, self.rung);
        if self.precise_hdr() {
            let rc = &mut encode_config.rcParams;
            rc.qpMapMode = NV_ENC_QP_MAP_MODE::DELTA;
            rc.set_enableAQ(0);
            rc.set_enableTemporalAQ(0);
            rc.uDcQPIndexOffset = -63;
            rc.vDcQPIndexOffset = -63;
            rc.cbQPIndexOffset = -63;
            rc.crQPIndexOffset = -63;
            rc.vbvBufferSize = rc.vbvBufferSize.saturating_mul(4);
            // Start the cold carrier with one frame of credit.
            rc.vbvInitialDelay = config.vbv_bits();
        }

        // SAFETY: zero is valid; required fields set below.
        let mut init: Box<NV_ENC_INITIALIZE_PARAMS> = Box::new(unsafe { std::mem::zeroed() });
        init.version = self.rung.initialize_params_ver();
        init.encodeGUID = self.codec.guid();
        init.presetGUID = preset_guid;
        init.encodeWidth = config.width;
        init.encodeHeight = config.height;
        init.darWidth = config.width;
        init.darHeight = config.height;
        init.frameRateNum = config.fps;
        init.frameRateDen = 1;
        init.enableEncodeAsync = 0;
        init.enablePTD = 1;
        init.encodeConfig = &mut *encode_config;
        init.maxEncodeWidth = config.width;
        init.maxEncodeHeight = config.height;
        init.tuningInfo = tuning;
        // SAFETY: `init` and `encode_config` live across the call; NVENC
        // copies the configuration during initialization.
        if running {
            // Change rate control on the existing session. Keep timestamps,
            // reference pictures and the sequence of output frames intact.
            let mut update: Box<NV_ENC_RECONFIGURE_PARAMS> =
                Box::new(unsafe { std::mem::zeroed() });
            update.version = self.rung.reconfigure_params_ver();
            update.reInitEncodeParams = *init;
            let status = unsafe {
                self.api
                    .nvEncReconfigureEncoder
                    .context("driver lacks nvEncReconfigureEncoder")?(
                    self.encoder, &mut *update
                )
            };
            self.check(status, "nvEncReconfigureEncoder")
        } else {
            let status = unsafe {
                self.api
                    .nvEncInitializeEncoder
                    .context("driver lacks nvEncInitializeEncoder")?(
                    self.encoder, &mut *init
                )
            };
            self.check(status, "nvEncInitializeEncoder")
        }
    }

    fn require_codec(&self) -> Result<()> {
        let mut count = 0u32;
        // SAFETY: valid session, out-parameter.
        let status = unsafe {
            self.api
                .nvEncGetEncodeGUIDCount
                .context("driver lacks nvEncGetEncodeGUIDCount")?(
                self.encoder, &mut count
            )
        };
        self.check(status, "nvEncGetEncodeGUIDCount")?;
        let mut guids = vec![
            GUID {
                Data1: 0,
                Data2: 0,
                Data3: 0,
                Data4: [0; 8]
            };
            count as usize
        ];
        let mut written = 0u32;
        // SAFETY: `guids` has room for `count` entries.
        let status = unsafe {
            self.api
                .nvEncGetEncodeGUIDs
                .context("driver lacks nvEncGetEncodeGUIDs")?(
                self.encoder,
                guids.as_mut_ptr(),
                count,
                &mut written,
            )
        };
        self.check(status, "nvEncGetEncodeGUIDs")?;
        guids.truncate(written as usize);
        if !guids.contains(&self.codec.guid()) {
            bail!("this NVIDIA GPU has no {} encoder", self.codec.media().name());
        }
        Ok(())
    }

    fn query_cap(&self, cap: NV_ENC_CAPS) -> Result<c_int> {
        // SAFETY: zero is valid; `version` and `capsToQuery` set below.
        let mut param: NV_ENC_CAPS_PARAM = unsafe { std::mem::zeroed() };
        param.version = self.rung.caps_param_ver();
        param.capsToQuery = cap;
        let mut value: c_int = 0;
        // SAFETY: valid session, initialized cap query, and out-parameter.
        let status = unsafe {
            self.api
                .nvEncGetEncodeCaps
                .context("driver lacks nvEncGetEncodeCaps")?(
                self.encoder,
                self.codec.guid(),
                &mut param,
                &mut value,
            )
        };
        self.check(status, "nvEncGetEncodeCaps")?;
        Ok(value)
    }

    fn require_input_format(&self, expected: NV_ENC_BUFFER_FORMAT) -> Result<()> {
        let mut count = 0u32;
        // SAFETY: valid session, out-parameter.
        let status = unsafe {
            self.api
                .nvEncGetInputFormatCount
                .context("driver lacks nvEncGetInputFormatCount")?(
                self.encoder,
                self.codec.guid(),
                &mut count,
            )
        };
        self.check(status, "nvEncGetInputFormatCount")?;
        let mut formats = vec![NV_ENC_BUFFER_FORMAT::UNDEFINED; count as usize];
        let mut written = 0u32;
        // SAFETY: `formats` has room for `count` entries.
        let status = unsafe {
            self.api
                .nvEncGetInputFormats
                .context("driver lacks nvEncGetInputFormats")?(
                self.encoder,
                self.codec.guid(),
                formats.as_mut_ptr(),
                count,
                &mut written,
            )
        };
        self.check(status, "nvEncGetInputFormats")?;
        formats.truncate(written as usize);
        ensure!(
            formats.contains(&expected),
            "this NVIDIA GPU encoder does not accept {} input buffers ({expected:?})",
            self.format.name()
        );
        Ok(())
    }

    fn check_caps(&mut self, config: &EncoderConfig) -> Result<()> {
        // Check hardware dimension bounds when reported by the driver.
        if let Ok(min_w) = self.query_cap(NV_ENC_CAPS::WIDTH_MIN)
            && min_w > 0
        {
            self.minimum_size.0 = (min_w as u32).max(2);
            ensure!(
                config.width >= min_w as u32,
                "NVENC minimum width is {min_w}, got {}",
                config.width
            );
        }
        if let Ok(max_w) = self.query_cap(NV_ENC_CAPS::WIDTH_MAX)
            && max_w > 0
        {
            ensure!(
                config.width <= max_w as u32,
                "NVENC maximum width is {max_w}, got {}",
                config.width
            );
        }
        if let Ok(min_h) = self.query_cap(NV_ENC_CAPS::HEIGHT_MIN)
            && min_h > 0
        {
            self.minimum_size.1 = (min_h as u32).max(2);
            ensure!(
                config.height >= min_h as u32,
                "NVENC minimum height is {min_h}, got {}",
                config.height
            );
        }
        if let Ok(max_h) = self.query_cap(NV_ENC_CAPS::HEIGHT_MAX)
            && max_h > 0
        {
            ensure!(
                config.height <= max_h as u32,
                "NVENC maximum height is {max_h}, got {}",
                config.height
            );
        }

        if self.format.is_10bit() {
            let support_10bit = self
                .query_cap(NV_ENC_CAPS::SUPPORT_10BIT_ENCODE)
                .context("querying AV1 10-bit NVENC capability")?;
            ensure!(
                support_10bit != 0,
                "this NVIDIA GPU does not support 10-bit AV1 encoding"
            );
            self.require_input_format(buffer_format(self.format))?;
        }
        Ok(())
    }

    fn create_buffers(&mut self, input_pref: InputPathPreference) -> Result<()> {
        // Create bitstream buffer first so both input backends share it.
        // SAFETY: zero is valid; required fields set below.
        let mut output: Box<NV_ENC_CREATE_BITSTREAM_BUFFER> =
            Box::new(unsafe { std::mem::zeroed() });
        output.version = self.rung.create_bitstream_buffer_ver();
        // SAFETY: valid initialized session and versioned in/out struct.
        let status = unsafe {
            self.api
                .nvEncCreateBitstreamBuffer
                .context("driver lacks nvEncCreateBitstreamBuffer")?(
                self.encoder, &mut *output
            )
        };
        self.check(status, "nvEncCreateBitstreamBuffer")?;
        self.output = output.bitstreamBuffer;

        match input_pref {
            InputPathPreference::NvencBuffer => self.create_nvenc_input_buffer(),
            InputPathPreference::CudaSurface => {
                let cuda = CudaInput::allocate_and_register(
                    self.primary.api,
                    &self.api,
                    self.encoder,
                    self.rung,
                    self.width,
                    self.height,
                    self.format,
                )?;
                self.input = InputBackend::Cuda(cuda);
                Ok(())
            }
            InputPathPreference::Auto => {
                match CudaInput::allocate_and_register(
                    self.primary.api,
                    &self.api,
                    self.encoder,
                    self.rung,
                    self.width,
                    self.height,
                    self.format,
                ) {
                    Ok(cuda) => {
                        self.input = InputBackend::Cuda(cuda);
                        Ok(())
                    }
                    Err(err) => {
                        self.cuda_fallback_reason = Some(err.to_string());
                        self.create_nvenc_input_buffer()
                    }
                }
            }
        }
    }

    fn create_nvenc_input_buffer(&mut self) -> Result<()> {
        // SAFETY: zero is valid; required fields set below.
        let mut input: Box<NV_ENC_CREATE_INPUT_BUFFER> = Box::new(unsafe { std::mem::zeroed() });
        input.version = self.rung.create_input_buffer_ver();
        input.width = self.width;
        input.height = self.height;
        input.bufferFmt = buffer_format(self.format);
        // SAFETY: valid initialized session and versioned in/out struct.
        let status = unsafe {
            self.api
                .nvEncCreateInputBuffer
                .context("driver lacks nvEncCreateInputBuffer")?(
                self.encoder, &mut *input
            )
        };
        self.check(status, "nvEncCreateInputBuffer")?;
        self.input = InputBackend::NvencBuffer {
            buffer: input.inputBuffer,
            pitch: self.width * self.format.bytes_per_sample() as u32,
        };
        Ok(())
    }

    /// Encode one packed frame (`NV12` or `P010`). Returns the packet and
    /// whether it is a key frame. The caller has checked `frame.len()`.
    pub(super) fn encode(&mut self, frame: &[u8], force_keyframe: bool) -> Result<(Vec<u8>, bool)> {
        let _current = self.primary.enter()?;
        let t0 = Instant::now();
        match &self.input {
            InputBackend::Cuda(cuda) => {
                cuda.upload_packed(self.primary.api, frame)?;
                let t_uploaded = Instant::now();
                let pitch = cuda.pitch() as u32;
                let registered = cuda.registered();
                let result =
                    self.encode_registered_cuda(registered, pitch, force_keyframe, t0, t_uploaded);
                if result.is_err()
                    && let InputBackend::Cuda(cuda) = &self.input
                {
                    cuda.sync_stream(self.primary.api);
                }
                result
            }
            InputBackend::NvencBuffer { .. } => {
                self.upload_nvenc_buffer(frame)?;
                let t_uploaded = Instant::now();
                let (input_buf, pitch) = match self.input {
                    InputBackend::NvencBuffer { buffer, pitch } => (buffer, pitch),
                    _ => unreachable!(),
                };
                self.submit_picture(input_buf, pitch, buffer_format(self.format), force_keyframe)?;
                let t_submitted = Instant::now();
                let out = self.read_bitstream()?;
                let t_done = Instant::now();
                self.last_timing = EncodeTiming {
                    upload_us: t_uploaded.saturating_duration_since(t0).as_micros() as u64,
                    submit_us: t_submitted
                        .saturating_duration_since(t_uploaded)
                        .as_micros() as u64,
                    bitstream_wait_us: t_done.saturating_duration_since(t_submitted).as_micros()
                        as u64,
                    total_us: t_done.saturating_duration_since(t0).as_micros() as u64,
                };
                Ok(out)
            }
            InputBackend::None => bail!("NVENC input buffer is not initialized"),
        }
    }

    /// Run `fill(device_ptr, pitch_bytes)` with the CUDA primary context
    /// current to populate the registered pitched device surface, then map and
    /// synchronously encode it.
    pub(super) fn encode_surface<F>(
        &mut self,
        force_keyframe: bool,
        fill: F,
    ) -> Result<(Vec<u8>, bool)>
    where
        F: FnOnce(u64, usize) -> Result<()>,
    {
        let (dptr, pitch, registered) = match &self.input {
            InputBackend::Cuda(cuda) => (cuda.dptr(), cuda.pitch(), cuda.registered()),
            InputBackend::NvencBuffer { .. } | InputBackend::None => {
                bail!(
                    "encode_surface requires InputPath::CudaSurface (active path: {})",
                    self.input_path().as_str()
                );
            }
        };
        let _current = self.primary.enter()?;
        let t0 = Instant::now();
        fill(dptr, pitch)?;
        let t_filled = Instant::now();
        self.encode_registered_cuda(registered, pitch as u32, force_keyframe, t0, t_filled)
    }

    fn encode_registered_cuda(
        &mut self,
        registered: NV_ENC_REGISTERED_PTR,
        pitch: u32,
        force_keyframe: bool,
        t0: Instant,
        t_uploaded: Instant,
    ) -> Result<(Vec<u8>, bool)> {
        if let (Some(blocks), InputBackend::Cuda(cuda)) = (&mut self.flat_blocks, &self.input) {
            blocks.analyze(cuda.dptr(), pitch, cuda.stream())?;
        }
        let mapped = MappedInput::map(
            &self.api,
            self.encoder,
            self.rung,
            registered,
            buffer_format(self.format),
        )?;
        self.submit_picture(mapped.handle(), pitch, mapped.buffer_fmt(), force_keyframe)?;
        let t_submitted = Instant::now();
        let out = self.read_bitstream()?;
        mapped.unmap(&self.api)?;
        let t_done = Instant::now();
        self.last_timing = EncodeTiming {
            upload_us: t_uploaded.saturating_duration_since(t0).as_micros() as u64,
            submit_us: t_submitted
                .saturating_duration_since(t_uploaded)
                .as_micros() as u64,
            bitstream_wait_us: t_done.saturating_duration_since(t_submitted).as_micros() as u64,
            total_us: t_done.saturating_duration_since(t0).as_micros() as u64,
        };
        Ok(out)
    }

    fn submit_picture(
        &mut self,
        input_buffer: NV_ENC_INPUT_PTR,
        pitch: u32,
        buf_fmt: NV_ENC_BUFFER_FORMAT,
        force_keyframe: bool,
    ) -> Result<()> {
        // SAFETY: zero is valid; required fields set below.
        let mut pic: Box<NV_ENC_PIC_PARAMS> = Box::new(unsafe { std::mem::zeroed() });
        pic.version = self.rung.pic_params_ver();
        if let Some(blocks) = &mut self.flat_blocks {
            let offsets = blocks.offsets();
            pic.qpDeltaMap = offsets.as_mut_ptr();
            pic.qpDeltaMapSize = offsets.len() as u32;
        }
        pic.inputWidth = self.width;
        pic.inputHeight = self.height;
        pic.inputPitch = pitch;
        pic.inputBuffer = input_buffer;
        pic.outputBitstream = self.output;
        pic.bufferFmt = buf_fmt;
        pic.pictureStruct = NV_ENC_PIC_STRUCT::FRAME;
        pic.frameIdx = self.frame_index;
        pic.inputTimeStamp = u64::from(self.frame_index);
        if force_keyframe {
            pic.encodePicFlags = NV_ENC_PIC_FLAG_FORCEIDR | NV_ENC_PIC_FLAG_OUTPUT_SPSPPS;
        }
        self.frame_index = self.frame_index.wrapping_add(1);
        // SAFETY: input and output buffers belong to this session and are
        // unlocked/mapped; `pic` lives across the call.
        let status = unsafe {
            self.api
                .nvEncEncodePicture
                .context("driver lacks nvEncEncodePicture")?(self.encoder, &mut *pic)
        };
        if status == NVENCSTATUS::ERR_NEED_MORE_INPUT {
            // Cannot happen with zero reorder delay and no B-frames; report
            // it rather than silently breaking the one-in, one-out contract.
            bail!("NVENC buffered a frame despite zero-latency settings");
        }
        self.check(status, "nvEncEncodePicture")
    }

    fn upload_nvenc_buffer(&mut self, frame: &[u8]) -> Result<()> {
        let input_buf = match self.input {
            InputBackend::NvencBuffer { buffer, .. } => buffer,
            _ => bail!("upload_nvenc_buffer called without NvencBuffer backend"),
        };
        // SAFETY: zero is valid; required fields set below.
        let mut lock: Box<NV_ENC_LOCK_INPUT_BUFFER> = Box::new(unsafe { std::mem::zeroed() });
        lock.version = self.rung.lock_input_buffer_ver();
        lock.inputBuffer = input_buf;
        // SAFETY: the input buffer belongs to this session and is not locked.
        let status = unsafe {
            self.api
                .nvEncLockInputBuffer
                .context("driver lacks nvEncLockInputBuffer")?(self.encoder, &mut *lock)
        };
        self.check(status, "nvEncLockInputBuffer")?;

        let height = self.height as usize;
        let pitch = lock.pitch as usize;
        let base = lock.bufferDataPtr.cast::<u8>();
        let mut locked_pitch = None;
        let result = if base.is_null() {
            Err(anyhow!("nvEncLockInputBuffer returned a null pointer"))
        } else {
            validate_input_pitch(pitch, self.width, self.format).map(|row_bytes| {
                // SAFETY: the locked surface holds `pitch * height * 3 / 2`
                // bytes; `row_bytes <= pitch` and `frame.len() == row_bytes * height * 3 / 2`.
                unsafe { copy_packed_to_pitched(base, pitch, frame, row_bytes, height) };
                locked_pitch = Some(lock.pitch);
            })
        };
        // SAFETY: unlock the buffer locked above, also after a failure.
        let status = unsafe {
            self.api
                .nvEncUnlockInputBuffer
                .context("driver lacks nvEncUnlockInputBuffer")?(self.encoder, input_buf)
        };
        result?;
        if let Some(new_pitch) = locked_pitch
            && let InputBackend::NvencBuffer { pitch, .. } = &mut self.input
        {
            *pitch = new_pitch;
        }
        self.check(status, "nvEncUnlockInputBuffer")
    }

    fn read_bitstream(&mut self) -> Result<(Vec<u8>, bool)> {
        // SAFETY: zero is valid; `doNotWait` stays 0 so the lock blocks
        // until this frame's encode is done.
        let mut lock: Box<NV_ENC_LOCK_BITSTREAM> = Box::new(unsafe { std::mem::zeroed() });
        lock.version = self.rung.lock_bitstream_ver();
        lock.outputBitstream = self.output;
        // SAFETY: the bitstream buffer belongs to this session.
        let status = unsafe {
            self.api
                .nvEncLockBitstream
                .context("driver lacks nvEncLockBitstream")?(self.encoder, &mut *lock)
        };
        self.check(status, "nvEncLockBitstream")?;
        let size = lock.bitstreamSizeInBytes as usize;
        let data = lock.bitstreamBufferPtr.cast::<u8>();
        let packet = if size == 0 {
            Err(anyhow!("NVENC returned an empty video packet"))
        } else if data.is_null() {
            Err(anyhow!("NVENC returned a null bitstream pointer"))
        } else {
            // SAFETY: NVENC guarantees `size` readable bytes until unlock.
            Ok(unsafe { std::slice::from_raw_parts(data, size) }.to_vec())
        };
        // AV1 `I` is an intra-only frame, which is not a random-access point.
        let keyframe = lock.pictureType == NV_ENC_PIC_TYPE::IDR;
        // SAFETY: unlock the bitstream locked above, also after a failure.
        let status = unsafe {
            self.api
                .nvEncUnlockBitstream
                .context("driver lacks nvEncUnlockBitstream")?(self.encoder, self.output)
        };
        let packet = packet?;
        self.check(status, "nvEncUnlockBitstream")?;
        Ok((packet, keyframe))
    }

    fn check(&self, status: NVENCSTATUS, call: &'static str) -> Result<()> {
        check_status(&self.api, self.encoder, status, call)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let Ok(_current) = self.primary.enter() else {
            if let Some(blocks) = self.flat_blocks.take() {
                std::mem::forget(blocks);
            }
            return;
        };
        // Teardown failures are ignored: the session is going away and
        // there is no caller to report them to. Never panic here.
        // SAFETY: every handle was created by this session on this thread
        // and is destroyed once; no buffer is locked or mapped between calls.
        unsafe {
            let has_input = !matches!(self.input, InputBackend::None);
            if has_input || !self.output.is_null() {
                let mut eos: NV_ENC_PIC_PARAMS = std::mem::zeroed();
                eos.version = self.rung.pic_params_ver();
                eos.encodePicFlags = NV_ENC_PIC_FLAG_EOS;
                if let Some(call) = self.api.nvEncEncodePicture {
                    call(self.encoder, &mut eos);
                }
            }
            match &mut self.input {
                InputBackend::Cuda(cuda) => cuda.unregister(&self.api, self.encoder),
                InputBackend::NvencBuffer { buffer, .. } => {
                    if !buffer.is_null()
                        && let Some(call) = self.api.nvEncDestroyInputBuffer
                    {
                        call(self.encoder, *buffer);
                    }
                }
                InputBackend::None => {}
            }
            if !self.output.is_null()
                && let Some(call) = self.api.nvEncDestroyBitstreamBuffer
            {
                call(self.encoder, self.output);
            }
            if let Some(call) = self.api.nvEncDestroyEncoder {
                call(self.encoder);
            }
            drop(self.flat_blocks.take());
            // Free CUDA device memory and IO stream AFTER `nvEncDestroyEncoder`
            // so NVENC cannot reference them during session teardown.
            if let InputBackend::Cuda(cuda) = &mut self.input {
                cuda.free_cuda(self.primary.api);
            }
        }
    }
}

pub(super) fn check_status(
    api: &NV_ENCODE_API_FUNCTION_LIST,
    encoder: *mut c_void,
    status: NVENCSTATUS,
    call: &'static str,
) -> Result<()> {
    match NvencStatusCode::from_raw(status) {
        Ok(()) => Ok(()),
        Err(code) => {
            let detail = last_error(api, encoder);
            Err(anyhow!(
                "{call} failed: {code:?}{}",
                detail.map(|d| format!(" ({d})")).unwrap_or_default()
            ))
        }
    }
}

pub(super) const fn buffer_format(format: InputFormat) -> NV_ENC_BUFFER_FORMAT {
    match format {
        InputFormat::Nv12Bt709 => NV_ENC_BUFFER_FORMAT::NV12,
        InputFormat::P010Bt2020Pq => NV_ENC_BUFFER_FORMAT::YUV420_10BIT,
    }
}

/// Validate a locked NVENC input surface pitch (in bytes) against the packed
/// row byte width for `format`, returning the packed row byte width.
fn validate_input_pitch(pitch: usize, width: u32, format: InputFormat) -> Result<usize> {
    let bytes_per_sample = format.bytes_per_sample();
    let row_bytes = width as usize * bytes_per_sample;
    if pitch < row_bytes || !pitch.is_multiple_of(bytes_per_sample) {
        bail!(
            "nvEncLockInputBuffer returned pitch {pitch} bytes for {} row width {row_bytes} bytes ({width} px)",
            format.name()
        );
    }
    Ok(row_bytes)
}

/// Copy packed 4:2:0 semi-planar rows (`height` luma rows followed by
/// `height / 2` interleaved UV rows) into a pitched NVENC surface.
///
/// Both NV12 (`row_bytes = width`) and P010 (`row_bytes = width * 2`) place
/// the interleaved UV plane immediately after the `height` pitched luma rows
/// at byte offset `pitch * height`.
///
/// # Safety
/// `base` must point to a writable surface of at least `pitch * height * 3 / 2`
/// bytes, `row_bytes <= pitch`, and `frame.len() == row_bytes * height * 3 / 2`.
unsafe fn copy_packed_to_pitched(
    base: *mut u8,
    pitch: usize,
    frame: &[u8],
    row_bytes: usize,
    height: usize,
) {
    debug_assert_eq!(frame.len(), row_bytes * height * 3 / 2);
    for (row, src) in frame.chunks_exact(row_bytes).enumerate() {
        // SAFETY: caller guarantees `base` holds `pitch * height * 3 / 2` bytes
        // and `row < height * 3 / 2`, `row_bytes <= pitch`.
        unsafe { ptr::copy_nonoverlapping(src.as_ptr(), base.add(row * pitch), row_bytes) };
    }
}

/// Encoder settings on top of the P4 ultra-low-latency preset. They match
/// the FFmpeg rendition path (`-rc cbr -bufsize <one frame> -g N -bf 0
/// -rc-lookahead 0 -delay 0 -zerolatency 1 -forced-idr 1`).
fn apply_config(
    encode: &mut NV_ENC_CONFIG,
    config: &EncoderConfig,
    codec: NativeCodec,
    format: InputFormat,
    rung: NvencApiVersion,
) {
    let gop = if config.gop == 0 {
        NVENC_INFINITE_GOPLENGTH
    } else {
        config.gop
    };
    encode.profileGUID = match codec {
        NativeCodec::Av1 => NV_ENC_AV1_PROFILE_MAIN_GUID,
        NativeCodec::Hevc => NV_ENC_HEVC_PROFILE_MAIN_GUID,
        NativeCodec::H264 => NV_ENC_H264_PROFILE_HIGH_GUID,
    };
    encode.gopLength = gop;
    encode.frameIntervalP = 1;

    let rc = &mut encode.rcParams;
    rc.rateControlMode = NV_ENC_PARAMS_RC_MODE::CBR;
    rc.averageBitRate = config.bitrate();
    rc.maxBitRate = config.bitrate();
    rc.vbvBufferSize = config.vbv_bits();
    // Busy 1440p60 AV1 overshot a steady 7.5 Mbps request after about
    // a minute with just one frame of VBV. Leave a second frame of
    // headroom while keeping the same initial credit and no lookahead.
    if codec == NativeCodec::Av1 && !format.is_10bit() {
        rc.vbvBufferSize = rc.vbvBufferSize.saturating_mul(2);
    }
    rc.vbvInitialDelay = config.vbv_bits();
    rc.multiPass = if format.quarter_resolution_rate_analysis() {
        NV_ENC_MULTI_PASS::TWO_PASS_QUARTER_RESOLUTION
    } else {
        NV_ENC_MULTI_PASS::DISABLED
    };
    rc.lookaheadDepth = 0;
    rc.set_enableLookahead(0);
    rc.set_zeroReorderDelay(1);

    // Preserve the driver's preset for the selected codec. Each IDR must
    // carry its own parameter sets so viewers can join between GOPs.
    let set_sdr = |vui: &mut NV_ENC_CONFIG_H264_VUI_PARAMETERS| {
        vui.videoSignalTypePresentFlag = 1;
        vui.videoFullRangeFlag = 0;
        vui.colourDescriptionPresentFlag = 1;
        vui.colourPrimaries = NV_ENC_VUI_COLOR_PRIMARIES::BT709;
        vui.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC::BT709;
        vui.colourMatrix = NV_ENC_VUI_MATRIX_COEFFS::BT709;
    };
    match codec {
        NativeCodec::H264 => {
            // SAFETY: the preset was queried with the H.264 GUID.
            let h = unsafe { &mut encode.encodeCodecConfig.h264Config };
            h.idrPeriod = gop;
            h.set_repeatSPSPPS(1);
            h.set_disableSPSPPS(0);
            h.set_enableIntraRefresh(0);
            h.chromaFormatIDC = 1;
            set_sdr(&mut h.h264VUIParameters);
            // H.264 gained its bit-depth fields in SDK 13.0 (HEVC and AV1 in
            // 12.2). On a 12.2 driver these offsets are `reserved1`, which
            // must stay zero or the driver may reject the configuration.
            if rung >= NvencApiVersion::V13_0 {
                h.inputBitDepth = NV_ENC_BIT_DEPTH::DEPTH_8;
                h.outputBitDepth = NV_ENC_BIT_DEPTH::DEPTH_8;
            }
            return;
        }
        NativeCodec::Hevc => {
            // SAFETY: the preset was queried with the HEVC GUID.
            let h = unsafe { &mut encode.encodeCodecConfig.hevcConfig };
            h.idrPeriod = gop;
            h.set_repeatSPSPPS(1);
            h.set_disableSPSPPS(0);
            h.set_enableIntraRefresh(0);
            h.set_chromaFormatIDC(1);
            set_sdr(&mut h.hevcVUIParameters);
            if rung >= NvencApiVersion::V12_2 {
                h.inputBitDepth = NV_ENC_BIT_DEPTH::DEPTH_8;
                h.outputBitDepth = NV_ENC_BIT_DEPTH::DEPTH_8;
            } else {
                h.set_pixelBitDepthMinus8(0);
            }
            return;
        }
        NativeCodec::Av1 => {}
    }
    // SAFETY: the session encodes AV1, so `av1Config` is the active member.
    let av1 = unsafe { &mut encode.encodeCodecConfig.av1Config };
    av1.idrPeriod = gop;
    av1.set_repeatSeqHdr(1);
    av1.set_disableSeqHdr(0);
    av1.set_outputAnnexBFormat(0);
    av1.set_enableIntraRefresh(0);
    av1.set_chromaFormatIDC(1);
    match format {
        InputFormat::Nv12Bt709 => {
            av1.colorPrimaries = NV_ENC_VUI_COLOR_PRIMARIES::BT709;
            av1.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC::BT709;
            av1.matrixCoefficients = NV_ENC_VUI_MATRIX_COEFFS::BT709;
        }
        InputFormat::P010Bt2020Pq => {
            av1.colorPrimaries = NV_ENC_VUI_COLOR_PRIMARIES::BT2020;
            av1.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC::SMPTE2084;
            av1.matrixCoefficients = NV_ENC_VUI_MATRIX_COEFFS::BT2020_NCL;
        }
    }
    av1.colorRange = 0;
    // SDK 12.2+ moved bit depth to standalone `inputBitDepth`/`outputBitDepth`
    // and repurposed bits 12..17 of `bit_fields`; SDK <= 12.1 encodes bit depth
    // minus 8 in those bitfield slots and treats the standalone fields as reserved.
    if rung >= NvencApiVersion::V12_2 {
        let depth = if format.is_10bit() {
            NV_ENC_BIT_DEPTH::DEPTH_10
        } else {
            NV_ENC_BIT_DEPTH::DEPTH_8
        };
        av1.inputBitDepth = depth;
        av1.outputBitDepth = depth;
    } else {
        let minus8 = if format.is_10bit() { 2 } else { 0 };
        av1.set_inputPixelBitDepthMinus8_12x(minus8);
        av1.set_pixelBitDepthMinus8_12x(minus8);
    }
}

/// Open a CUDA-device session, walking the API ladder down from the
/// version the function list was created with.
fn open_session(
    api: &'static NvencApi,
    context: *mut c_void,
) -> Result<(
    *mut c_void,
    NvencApiVersion,
    Box<NV_ENCODE_API_FUNCTION_LIST>,
)> {
    for rung in API_VERSION_LADDER {
        if rung > api.created_with {
            continue;
        }
        let table = match api.create_function_list(rung) {
            Ok(table) => Box::new(table),
            Err(NVENCSTATUS::ERR_INVALID_VERSION) => continue,
            Err(error) => bail!("could not obtain NVENC function list: {error:?}"),
        };
        let open_encoder = table
            .nvEncOpenEncodeSessionEx
            .context("driver lacks nvEncOpenEncodeSessionEx")?;
        let destroy = table
            .nvEncDestroyEncoder
            .context("driver lacks nvEncDestroyEncoder")?;
        ensure!(
            table.nvEncDestroyInputBuffer.is_some() && table.nvEncDestroyBitstreamBuffer.is_some(),
            "driver lacks NVENC buffer cleanup functions"
        );
        // SAFETY: zero is valid; required fields set below.
        let mut open: NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS = unsafe { std::mem::zeroed() };
        open.version = rung.open_encode_session_ex_params_ver();
        open.deviceType = NV_ENC_DEVICE_TYPE::CUDA;
        open.device = context;
        open.apiVersion = rung.nvencapi_version();
        let mut encoder: *mut c_void = ptr::null_mut();
        // SAFETY: `open` and `encoder` live across the call.
        let status = unsafe { open_encoder(&mut open, &mut encoder) };
        if status == NVENCSTATUS::SUCCESS {
            return Ok((encoder, rung, table));
        }
        let detail = last_error(&table, encoder);
        if !encoder.is_null() {
            // The header requires destroying even a failed session handle.
            // SAFETY: handle returned by the call above, destroyed once.
            unsafe { destroy(encoder) };
        }
        if status != NVENCSTATUS::ERR_INVALID_VERSION {
            let code = NvencStatusCode::from_raw(status).err();
            bail!(
                "nvEncOpenEncodeSessionEx failed: {code:?}{}",
                detail.map(|d| format!(" ({d})")).unwrap_or_default()
            );
        }
    }
    bail!("the NVIDIA driver accepted no NVENC API version from 12.0 to 13.1")
}

fn last_error(api: &NV_ENCODE_API_FUNCTION_LIST, encoder: *mut c_void) -> Option<String> {
    if encoder.is_null() {
        return None;
    }
    // SAFETY: valid session handle; the driver returns a NUL-terminated
    // string it owns, which is copied before the next NVENC call.
    let text = unsafe { api.nvEncGetLastErrorString?(encoder) };
    if text.is_null() {
        return None;
    }
    let text = unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .trim()
        .to_owned();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hevc_on_demand_keeps_low_delay_and_repeat_headers() {
        let config = EncoderConfig { width: 2560, height: 1440, fps: 60, kbps: 15_000, gop: 0 };
        for rung in [
            NvencApiVersion::V12_0,
            NvencApiVersion::V12_2,
            NvencApiVersion::V13_0,
            NvencApiVersion::V13_1,
        ] {
            // SAFETY: zero is a valid starting value for the C preset.
            let mut encode: NV_ENC_CONFIG = unsafe { std::mem::zeroed() };
            apply_config(&mut encode, &config, NativeCodec::Hevc, InputFormat::Nv12Bt709, rung);
            // SAFETY: apply_config selected the HEVC member of the union.
            let h = unsafe { encode.encodeCodecConfig.hevcConfig };
            assert_eq!(encode.gopLength, NVENC_INFINITE_GOPLENGTH);
            assert_eq!(h.idrPeriod, NVENC_INFINITE_GOPLENGTH);
            assert_eq!((h.repeatSPSPPS(), h.disableSPSPPS()), (1, 0));
            assert_eq!(encode.frameIntervalP, 1);
            assert_eq!(encode.rcParams.lookaheadDepth, 0);
            assert_eq!(encode.rcParams.vbvBufferSize, config.vbv_bits());
        }
    }

    #[test]
    fn h26x_sdr_configuration_repeats_parameter_sets_across_driver_versions() {
        let config = EncoderConfig { width: 640, height: 360, fps: 30, kbps: 1000, gop: 30 };
        for rung in [
            NvencApiVersion::V12_0,
            NvencApiVersion::V12_2,
            NvencApiVersion::V13_0,
            NvencApiVersion::V13_1,
        ] {
            for codec in [NativeCodec::H264, NativeCodec::Hevc] {
                // The bit-depth fields exist from 12.2 for HEVC but only
                // from 13.0 for H.264; before that they are reserved zeros.
                let depth_from = if codec == NativeCodec::H264 {
                    NvencApiVersion::V13_0
                } else {
                    NvencApiVersion::V12_2
                };
                // SAFETY: zero is a valid starting value for the C preset.
                let mut encode: NV_ENC_CONFIG = unsafe { std::mem::zeroed() };
                apply_config(&mut encode, &config, codec, InputFormat::Nv12Bt709, rung);
                assert_eq!(encode.frameIntervalP, 1);
                assert_eq!(encode.rcParams.averageBitRate, 1_000_000);
                assert_eq!(encode.rcParams.vbvBufferSize, config.vbv_bits());
                assert_eq!(encode.rcParams.vbvInitialDelay, config.vbv_bits());
                // SAFETY: access the member initialized for this codec.
                let (vui, depth) = unsafe {
                    if codec == NativeCodec::H264 {
                        assert_eq!(encode.profileGUID, NV_ENC_H264_PROFILE_HIGH_GUID);
                        let h = encode.encodeCodecConfig.h264Config;
                        assert_eq!((h.idrPeriod, h.repeatSPSPPS(), h.disableSPSPPS()), (30, 1, 0));
                        assert_eq!(h.inputBitDepth, h.outputBitDepth);
                        (h.h264VUIParameters, h.outputBitDepth)
                    } else {
                        assert_eq!(encode.profileGUID, NV_ENC_HEVC_PROFILE_MAIN_GUID);
                        let h = encode.encodeCodecConfig.hevcConfig;
                        assert_eq!((h.idrPeriod, h.repeatSPSPPS(), h.disableSPSPPS()), (30, 1, 0));
                        (h.hevcVUIParameters, h.outputBitDepth)
                    }
                };
                assert_eq!(vui.colourMatrix, NV_ENC_VUI_MATRIX_COEFFS::BT709);
                assert_eq!(vui.videoFullRangeFlag, 0);
                assert_eq!(depth, if rung >= depth_from {
                    NV_ENC_BIT_DEPTH::DEPTH_8
                } else {
                    NV_ENC_BIT_DEPTH::INVALID
                }, "{codec:?} at {rung:?}");
            }
        }
    }

    #[test]
    fn av1_sdr_keeps_one_frame_initial_credit_and_two_frame_vbv_without_reordering() {
        let config = EncoderConfig {
            width: 1280,
            height: 720,
            fps: 60,
            kbps: 4000,
            gop: 8,
        };
        // SAFETY: zero is valid for the C struct.
        let mut encode: NV_ENC_CONFIG = unsafe { std::mem::zeroed() };
        apply_config(
            &mut encode,
            &config,
            NativeCodec::Av1,
            InputFormat::Nv12Bt709,
            NvencApiVersion::V13_1,
        );
        assert_eq!(encode.gopLength, 8);
        assert_eq!(encode.frameIntervalP, 1);
        assert_eq!(encode.rcParams.rateControlMode, NV_ENC_PARAMS_RC_MODE::CBR);
        assert_eq!(encode.rcParams.averageBitRate, 4_000_000);
        assert_eq!(encode.rcParams.maxBitRate, 4_000_000);
        assert_eq!(encode.rcParams.vbvBufferSize, 134_000);
        assert_eq!(encode.rcParams.vbvInitialDelay, 67_000);
        assert_eq!(encode.rcParams.zeroReorderDelay(), 1);
        assert_eq!(encode.rcParams.enableLookahead(), 0);
        let av1 = unsafe { encode.encodeCodecConfig.av1Config };
        assert_eq!(av1.idrPeriod, 8);
        assert_eq!(av1.repeatSeqHdr(), 1);
        assert_eq!(av1.chromaFormatIDC(), 1);
        assert_eq!(av1.colorPrimaries, NV_ENC_VUI_COLOR_PRIMARIES::BT709);
        assert_eq!(
            av1.transferCharacteristics,
            NV_ENC_VUI_TRANSFER_CHARACTERISTIC::BT709
        );
        assert_eq!(av1.matrixCoefficients, NV_ENC_VUI_MATRIX_COEFFS::BT709);
        assert_eq!(av1.colorRange, 0);
        assert_eq!(av1.inputBitDepth, NV_ENC_BIT_DEPTH::DEPTH_8);
        assert_eq!(av1.outputBitDepth, NV_ENC_BIT_DEPTH::DEPTH_8);

        let infinite = EncoderConfig { gop: 0, ..config };
        let mut legacy: NV_ENC_CONFIG = unsafe { std::mem::zeroed() };
        apply_config(
            &mut legacy,
            &infinite,
            NativeCodec::Av1,
            InputFormat::Nv12Bt709,
            NvencApiVersion::V12_0,
        );
        assert_eq!(legacy.gopLength, NVENC_INFINITE_GOPLENGTH);
        let av1_legacy = unsafe { legacy.encodeCodecConfig.av1Config };
        assert_eq!(av1_legacy.idrPeriod, NVENC_INFINITE_GOPLENGTH);
        assert_eq!(av1_legacy.inputPixelBitDepthMinus8_12x(), 0);
        assert_eq!(av1_legacy.pixelBitDepthMinus8_12x(), 0);
        assert_eq!(av1_legacy.inputBitDepth, NV_ENC_BIT_DEPTH::INVALID);
        assert_eq!(av1_legacy.outputBitDepth, NV_ENC_BIT_DEPTH::INVALID);
    }

    #[test]
    fn hdr_pq_config_sets_10bit_bt2020_across_api_rungs() {
        let config = EncoderConfig {
            width: 3840,
            height: 2160,
            fps: 60,
            kbps: 25_000,
            gop: 60,
        };
        for rung in [
            NvencApiVersion::V12_2,
            NvencApiVersion::V13_0,
            NvencApiVersion::V13_1,
        ] {
            let mut encode: NV_ENC_CONFIG = unsafe { std::mem::zeroed() };
            apply_config(&mut encode, &config, NativeCodec::Av1, InputFormat::P010Bt2020Pq, rung);
            assert_eq!(encode.profileGUID, NV_ENC_AV1_PROFILE_MAIN_GUID);
            assert_eq!(encode.rcParams.rateControlMode, NV_ENC_PARAMS_RC_MODE::CBR);
            let av1 = unsafe { encode.encodeCodecConfig.av1Config };
            assert_eq!(av1.chromaFormatIDC(), 1);
            assert_eq!(av1.repeatSeqHdr(), 1);
            assert_eq!(av1.colorPrimaries, NV_ENC_VUI_COLOR_PRIMARIES::BT2020);
            assert_eq!(
                av1.transferCharacteristics,
                NV_ENC_VUI_TRANSFER_CHARACTERISTIC::SMPTE2084
            );
            assert_eq!(av1.matrixCoefficients, NV_ENC_VUI_MATRIX_COEFFS::BT2020_NCL);
            assert_eq!(av1.colorRange, 0);
            assert_eq!(av1.inputBitDepth, NV_ENC_BIT_DEPTH::DEPTH_10);
            assert_eq!(av1.outputBitDepth, NV_ENC_BIT_DEPTH::DEPTH_10);
            // 12.2+ must not clobber bits 12..17 with legacy bit-depth flags.
            assert_eq!(av1.enableLTR(), 0);
            assert_eq!(av1.enableTemporalSVC(), 0);
            assert_eq!(av1.outputMaxCll(), 0);
            assert_eq!(av1.outputMasteringDisplay(), 0);
        }

        for rung in [NvencApiVersion::V12_0, NvencApiVersion::V12_1] {
            let mut encode: NV_ENC_CONFIG = unsafe { std::mem::zeroed() };
            apply_config(&mut encode, &config, NativeCodec::Av1, InputFormat::P010Bt2020Pq, rung);
            assert_eq!(encode.profileGUID, NV_ENC_AV1_PROFILE_MAIN_GUID);
            let av1 = unsafe { encode.encodeCodecConfig.av1Config };
            assert_eq!(av1.colorPrimaries, NV_ENC_VUI_COLOR_PRIMARIES::BT2020);
            assert_eq!(
                av1.transferCharacteristics,
                NV_ENC_VUI_TRANSFER_CHARACTERISTIC::SMPTE2084
            );
            assert_eq!(av1.matrixCoefficients, NV_ENC_VUI_MATRIX_COEFFS::BT2020_NCL);
            assert_eq!(av1.colorRange, 0);
            assert_eq!(av1.inputPixelBitDepthMinus8_12x(), 2);
            assert_eq!(av1.pixelBitDepthMinus8_12x(), 2);
            // <= 12.1 must leave post-12.1 fields zeroed.
            assert_eq!(av1.inputBitDepth, NV_ENC_BIT_DEPTH::INVALID);
            assert_eq!(av1.outputBitDepth, NV_ENC_BIT_DEPTH::INVALID);
        }
    }

    #[test]
    fn p010_pitch_validation_and_row_copy_use_byte_pitch() {
        assert_eq!(
            buffer_format(InputFormat::Nv12Bt709),
            NV_ENC_BUFFER_FORMAT::NV12
        );
        assert_eq!(
            buffer_format(InputFormat::P010Bt2020Pq),
            NV_ENC_BUFFER_FORMAT::YUV420_10BIT
        );

        assert_eq!(
            validate_input_pitch(640, 640, InputFormat::Nv12Bt709).unwrap(),
            640
        );
        assert_eq!(
            validate_input_pitch(768, 640, InputFormat::Nv12Bt709).unwrap(),
            640
        );
        assert!(validate_input_pitch(639, 640, InputFormat::Nv12Bt709).is_err());

        // P010 needs width * 2 bytes per row and even byte pitch.
        assert!(validate_input_pitch(640, 640, InputFormat::P010Bt2020Pq).is_err());
        assert!(validate_input_pitch(1279, 640, InputFormat::P010Bt2020Pq).is_err());
        assert!(validate_input_pitch(1281, 640, InputFormat::P010Bt2020Pq).is_err());
        assert_eq!(
            validate_input_pitch(1280, 640, InputFormat::P010Bt2020Pq).unwrap(),
            1280
        );
        assert_eq!(
            validate_input_pitch(1536, 640, InputFormat::P010Bt2020Pq).unwrap(),
            1280
        );

        // 4x2 P010: row_bytes = 8, 2 luma rows + 1 UV row = 3 rows, pitch = 12.
        let width = 4u32;
        let height = 2usize;
        let row_bytes = validate_input_pitch(12, width, InputFormat::P010Bt2020Pq).unwrap();
        let src: Vec<u8> = (0u8..24).collect();
        let mut dst = vec![0xAAu8; 12 * 3];
        // SAFETY: `dst` has 12 * 3 == pitch * height * 3 / 2 bytes, `row_bytes == 8 <= 12`.
        unsafe { copy_packed_to_pitched(dst.as_mut_ptr(), 12, &src, row_bytes, height) };
        assert_eq!(&dst[0..8], &src[0..8]);
        assert_eq!(&dst[8..12], &[0xAA; 4]);
        assert_eq!(&dst[12..20], &src[8..16]);
        assert_eq!(&dst[20..24], &[0xAA; 4]);
        assert_eq!(&dst[24..32], &src[16..24]);
        assert_eq!(&dst[32..36], &[0xAA; 4]);
    }
}
