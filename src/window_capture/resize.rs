use super::texture::tex2d;
use super::{
    SourcePixels,
    generated::{blob_bytes, compile_source},
};
use anyhow::{Context, Result, ensure};
use windows::Win32::Graphics::{
    Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, Direct3D11::*, Dxgi::Common::*,
    Dxgi::DXGI_ERROR_WAS_STILL_DRAWING,
};
use windows::core::s;

const MAX: (u32, u32) = (3840, 2160);
const STRIP: u32 = 2048;

pub(super) fn fitted_size((w, h): (u32, u32)) -> Result<(u32, u32)> {
    ensure!(
        (2..=16384).contains(&w) && (2..=16384).contains(&h),
        "source dimensions cannot be encoded as AV1 4:2:0: {w}x{h}"
    );
    if w <= MAX.0 && h <= MAX.1 {
        return Ok((w & !1, h & !1));
    }
    let nearest_even = |num: u32, den: u32| 2 * ((num + den) / (2 * den)).max(1);
    Ok(if w * MAX.1 >= h * MAX.0 {
        (MAX.0, nearest_even(h * MAX.0, w))
    } else {
        (nearest_even(w * MAX.1, h), MAX.1)
    })
}

fn texture(
    device: &ID3D11Device,
    size: (u32, u32),
    format: DXGI_FORMAT,
    bind: u32,
) -> Result<ID3D11Texture2D> {
    let desc = tex2d(size.0, size.1, format, D3D11_USAGE_DEFAULT, bind, 0);
    let mut output = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut output))? };
    output.context("creating D3D11 capture texture")
}

/// A stable, encoder-sized RGB texture. Exact-size images use a device copy.
/// Oversized images use a bounded texture for sampling, including when the
/// WGC texture cannot itself be bound as a shader resource.
pub(super) struct Retained {
    pub texture: ID3D11Texture2D,
    context: ID3D11DeviceContext,
    device: ID3D11Device,
    source: (u32, u32),
    output: (u32, u32),
    format: DXGI_FORMAT,
    scaler: Option<Scaler>,
}

impl Retained {
    pub fn scales(&self) -> bool {
        self.scaler.is_some()
    }
    /// Retain `source`-sized pictures at `output`, which is the even
    /// top-left crop of `source` (a device copy) or smaller (scaled).
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        source: (u32, u32),
        output: (u32, u32),
        pixels: SourcePixels,
    ) -> Result<Self> {
        ensure!(
            output.0 >= 2
                && output.1 >= 2
                && output.0.is_multiple_of(2)
                && output.1.is_multiple_of(2)
                && output.0 <= source.0
                && output.1 <= source.1,
            "retained output {output:?} does not fit the source {source:?}"
        );
        let format = match pixels {
            SourcePixels::Bgra8 => DXGI_FORMAT_B8G8R8A8_UNORM,
            SourcePixels::ScRgb16 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        };
        let scaling = output != (source.0 & !1, source.1 & !1);
        let texture = texture(
            device,
            output,
            format,
            if scaling {
                D3D11_BIND_RENDER_TARGET.0 as u32
            } else {
                0
            },
        )?;
        let scaler = if scaling {
            Some(Scaler::new(device, source, &texture, format, s!("ps_main"))?)
        } else {
            None
        };
        Ok(Self {
            texture,
            context: context.clone(),
            device: device.clone(),
            source,
            output,
            format,
            scaler,
        })
    }

    pub fn update(&mut self, input: &ID3D11Texture2D) -> Result<()> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { input.GetDesc(&mut desc) };
        ensure!(
            desc.Format == self.format
                && desc.Width >= self.source.0
                && desc.Height >= self.source.1
                && unsafe { input.GetDevice()? } == self.device,
            "capture texture changed format, geometry or device"
        );
        if let Some(scaler) = &self.scaler {
            scaler.draw(&self.context, input, self.source, self.output);
        } else {
            let area = D3D11_BOX {
                right: self.output.0,
                bottom: self.output.1,
                back: 1,
                ..Default::default()
            };
            unsafe {
                self.context.CopySubresourceRegion(
                    &self.texture,
                    0,
                    0,
                    0,
                    0,
                    input,
                    0,
                    Some(&area),
                );
            }
        }
        Ok(())
    }
}

/// Tightly-packed RGBA8 preview bytes and `(width, height)`.
pub(super) type PreviewPixels = (Vec<u8>, (u32, u32));

/// A downscaled RGBA8 copy of the encoder's retained texture (SDR BGRA8 or
/// HDR scRGB16 tone-mapped to sRGB) for the sharer's local preview: downscaled
/// and converted to RGBA8 on the GPU in one pass, then read back via
/// double-buffered staging textures with `DO_NOT_WAIT` so the capture/encode
/// loop never stalls on a GPU flush and the background JPEG encoder needs zero
/// CPU channel swizzle.
pub(super) struct Preview {
    target: ID3D11Texture2D,
    scaler: Scaler,
    staging: [ID3D11Texture2D; 2],
    /// Slot currently holding an in-flight GPU→staging copy waiting for `poll`.
    pending: Option<usize>,
    /// Next slot to copy into.
    write_idx: usize,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    input_format: DXGI_FORMAT,
    source: (u32, u32),
    size: (u32, u32),
}

impl Preview {
    /// For encoder pictures of `source` size and pixel format `pixels`.
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        source: (u32, u32),
        pixels: SourcePixels,
    ) -> Result<Self> {
        let size = super::live::preview_size(source);
        let (input_format, ps_entry) = match pixels {
            SourcePixels::Bgra8 => (DXGI_FORMAT_B8G8R8A8_UNORM, s!("ps_main")),
            SourcePixels::ScRgb16 => (DXGI_FORMAT_R16G16B16A16_FLOAT, s!("ps_hdr_preview")),
        };
        let target = texture(
            device,
            size,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D11_BIND_RENDER_TARGET.0 as u32,
        )?;
        let scaler = Scaler::new(device, source, &target, input_format, ps_entry)?;
        let desc = tex2d(
            size.0,
            size.1,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D11_USAGE_STAGING,
            0,
            D3D11_CPU_ACCESS_READ.0 as u32,
        );
        let make_staging = || -> Result<ID3D11Texture2D> {
            let mut staging = None;
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut staging))? };
            staging.context("creating the preview staging texture")
        };
        Ok(Self {
            target,
            scaler,
            staging: [make_staging()?, make_staging()?],
            pending: None,
            write_idx: 0,
            device: device.clone(),
            context: context.clone(),
            input_format,
            source,
            size,
        })
    }

    #[cfg(test)]
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Non-blockingly read back the pending staging texture if its GPU copy
    /// completed (`DO_NOT_WAIT`). Returns `Ok(None)` if no copy is pending or
    /// the GPU is still working on it.
    pub fn poll(&mut self) -> Result<Option<PreviewPixels>> {
        let Some(slot) = self.pending else {
            return Ok(None);
        };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let map_res = unsafe {
            self.context.Map(
                &self.staging[slot],
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut mapped),
            )
        };
        match map_res {
            Ok(()) => {
                self.pending = None;
                let pitch = mapped.RowPitch as usize;
                let row_bytes = self.size.0 as usize * 4;
                let h = self.size.1 as usize;
                let mut rgba = Vec::with_capacity(row_bytes * h);
                // SAFETY: the mapped staging texture has `h` rows of `pitch`
                // bytes until the Unmap below.
                unsafe {
                    let bytes = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * h);
                    if pitch == row_bytes {
                        rgba.extend_from_slice(&bytes[..row_bytes * h]);
                    } else {
                        for row in bytes.chunks_exact(pitch).take(h) {
                            rgba.extend_from_slice(&row[..row_bytes]);
                        }
                    }
                    self.context.Unmap(&self.staging[slot], 0);
                }
                Ok(Some((rgba, self.size)))
            }
            Err(err) if err.code() == DXGI_ERROR_WAS_STILL_DRAWING => Ok(None),
            Err(err) => {
                self.pending = None;
                Err(err.into())
            }
        }
    }

    /// Downscale `input` (the encoder's retained BGRA8 texture) into an RGBA8
    /// staging slot asynchronously without blocking. Does nothing if a prior
    /// copy is still pending readback.
    pub fn enqueue(&mut self, input: &ID3D11Texture2D) -> Result<bool> {
        if self.pending.is_some() {
            return Ok(false);
        }
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { input.GetDesc(&mut desc) };
        ensure!(
            desc.Format == self.input_format
                && desc.Width >= self.source.0
                && desc.Height >= self.source.1
                && unsafe { input.GetDevice()? } == self.device,
            "preview input texture changed format, geometry or device"
        );
        let slot = self.write_idx;
        self.scaler.draw(&self.context, input, self.source, self.size);
        unsafe {
            self.context
                .CopyResource(&self.staging[slot], &self.target);
            self.context.Flush();
        }
        self.pending = Some(slot);
        self.write_idx = 1 - slot;
        Ok(true)
    }
}

struct Scaler {
    strip: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
    target: ID3D11RenderTargetView,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    params: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    strip_size: (u32, u32),
}

impl Scaler {
    fn new(
        device: &ID3D11Device,
        source: (u32, u32),
        output: &ID3D11Texture2D,
        format: DXGI_FORMAT,
        ps_entry: windows::core::PCSTR,
    ) -> Result<Self> {
        let source_code = include_str!("resize.hlsl");
        let vertex = compile_source(
            source_code,
            s!("resize.hlsl"),
            "resize vertex",
            s!("vs_main"),
            s!("vs_5_0"),
        )?;
        let pixel = compile_source(
            source_code,
            s!("resize.hlsl"),
            "resize pixel",
            ps_entry,
            s!("ps_5_0"),
        )?;
        // One extra pixel on each side for bilinear filtering, plus roundoff at the far boundary.
        let strip_size = (source.0.min(STRIP + 3), source.1.min(STRIP + 3));
        let strip = texture(
            device,
            strip_size,
            format,
            D3D11_BIND_SHADER_RESOURCE.0 as u32,
        )?;
        let (mut vs, mut ps, mut view, mut target, mut params, mut sampler) =
            (None, None, None, None, None, None);
        unsafe {
            device.CreateVertexShader(blob_bytes(&vertex), None, Some(&mut vs))?;
            device.CreatePixelShader(blob_bytes(&pixel), None, Some(&mut ps))?;
            device.CreateShaderResourceView(&strip, None, Some(&mut view))?;
            device.CreateRenderTargetView(output, None, Some(&mut target))?;
            device.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: 32,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    ..Default::default()
                },
                None,
                Some(&mut params),
            )?;
            device.CreateSamplerState(
                &D3D11_SAMPLER_DESC {
                    Filter: D3D11_FILTER_MIN_MAG_LINEAR_MIP_POINT,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    ComparisonFunc: D3D11_COMPARISON_NEVER,
                    MaxLOD: f32::MAX,
                    ..Default::default()
                },
                Some(&mut sampler),
            )?;
        }
        Ok(Self {
            strip,
            strip_size,
            vs: vs.context("resize vertex shader")?,
            ps: ps.context("resize pixel shader")?,
            view: view.context("resize input view")?,
            target: target.context("resize target view")?,
            params: params.context("resize parameters")?,
            sampler: sampler.context("resize sampler")?,
        })
    }

    fn draw(
        &self,
        ctx: &ID3D11DeviceContext,
        input: &ID3D11Texture2D,
        (w, h): (u32, u32),
        (dw, dh): (u32, u32),
    ) {
        let tile_w = (STRIP * dw / w).max(1);
        let tile_h = (STRIP * dh / h).max(1);
        unsafe {
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(&self.vs, None);
            ctx.PSSetShader(&self.ps, None);
            ctx.OMSetRenderTargets(Some(&[Some(self.target.clone())]), None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(self.params.clone())]));
            ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            for y in (0..dh).step_by(tile_h as usize) {
                for x in (0..dw).step_by(tile_w as usize) {
                    let width = tile_w.min(dw - x);
                    let height = tile_h.min(dh - y);
                    let area = D3D11_BOX {
                        left: (x * w / dw).saturating_sub(1),
                        top: (y * h / dh).saturating_sub(1),
                        right: (((x + width) * w).div_ceil(dw) + 1).min(w),
                        bottom: (((y + height) * h).div_ceil(dh) + 1).min(h),
                        front: 0,
                        back: 1,
                    };
                    ctx.CopySubresourceRegion(&self.strip, 0, 0, 0, 0, input, 0, Some(&area));
                    let params = [
                        w as f32,
                        h as f32,
                        dw as f32,
                        dh as f32,
                        area.left as f32,
                        area.top as f32,
                        self.strip_size.0 as f32,
                        self.strip_size.1 as f32,
                    ];
                    ctx.UpdateSubresource(&self.params, 0, None, params.as_ptr().cast(), 0, 0);
                    ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                        TopLeftX: x as f32,
                        TopLeftY: y as f32,
                        Width: width as f32,
                        Height: height as f32,
                        MaxDepth: 1.0,
                        ..Default::default()
                    }]));
                    ctx.PSSetShaderResources(0, Some(&[Some(self.view.clone())]));
                    ctx.Draw(3, 0);
                    ctx.PSSetShaderResources(0, Some(&[None]));
                }
            }
            ctx.OMSetRenderTargets(Some(&[None]), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_retains_even_native_sizes_and_preserves_large_aspects() {
        for (input, output) in [
            ((640, 360), (640, 360)),
            ((641, 361), (640, 360)),
            ((5120, 1440), (3840, 1080)),
            ((2160, 3840), (1216, 2160)),
            ((16384, 16384), (2160, 2160)),
            ((3840, 2160), (3840, 2160)),
        ] {
            assert_eq!(fitted_size(input).unwrap(), output);
        }
        assert!(fitted_size((1, 400)).is_err());
    }

    #[test]
    #[ignore = "requires a Windows hardware D3D11 device"]
    fn synthetic_wide_and_portrait_gpu_resize_matches_bilinear_at_edges_and_seams() -> Result<()> {
        let (device, context) = crate::window_capture::pool::create_device()?;
        for (size, pixels) in [
            ((5121, 1441), SourcePixels::Bgra8),
            ((1081, 2561), SourcePixels::ScRgb16),
        ] {
            let (w, h) = size;
            let format = if pixels == SourcePixels::Bgra8 {
                DXGI_FORMAT_B8G8R8A8_UNORM
            } else {
                DXGI_FORMAT_R16G16B16A16_FLOAT
            };
            let step = if pixels == SourcePixels::Bgra8 { 4 } else { 8 };
            // Switching near black/white in BGRA and between -1 and 4 in scRGB
            // reveals a wrong interpolation origin, clipped highlights or a stale tile.
            let on = |x: u32, y: u32, c: u32| ((x / 3 + y / 7 + c) % 2) == 1;
            let mut data = vec![0u8; (w * h * step) as usize];
            for y in 0..h {
                for x in 0..w {
                    let offset = ((y * w + x) * step) as usize;
                    for c in 0..4 {
                        let high = on(x, y, c);
                        if step == 4 {
                            data[offset + c as usize] = if high { 235 } else { 17 };
                        } else {
                            let offset = offset + 2 * c as usize;
                            data[offset..offset + 2].copy_from_slice(
                                &(if high { 0x4400u16 } else { 0xbc00u16 }).to_le_bytes(),
                            );
                        }
                    }
                }
            }
            let input = texture(&device, size, format, 0)?;
            unsafe {
                context.UpdateSubresource(&input, 0, None, data.as_ptr().cast(), w * step, 0);
            }
            let mut retained = Retained::new(&device, &context, size, fitted_size(size)?, pixels)?;
            retained.update(&input)?;
            let (dw, dh) = retained.output;
            let check_texture = {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                unsafe {
                    retained.texture.GetDesc(&mut desc);
                }
                desc.Usage = D3D11_USAGE_STAGING;
                desc.BindFlags = 0;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                let mut read = None;
                unsafe {
                    device.CreateTexture2D(&desc, None, Some(&mut read))?;
                }
                read.context("creating resize readback")?
            };
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe {
                context.CopyResource(&check_texture, &retained.texture);
                context.Map(&check_texture, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            }
            let indices = |d: u32, s: u32| {
                let tile = (STRIP * d / s).max(1);
                let mut idx = vec![0, 1, d / 2, d - 2, d - 1];
                for seam in (tile..d).step_by(tile as usize) {
                    idx.extend([seam - 1, seam, seam + 1]);
                }
                idx.into_iter().filter(|&i| i < d).collect::<Vec<_>>()
            };
            for y in indices(dh, h) {
                for x in indices(dw, w) {
                    let pos = |i: u32, s: u32, d: u32| {
                        ((f64::from(i) + 0.5) * f64::from(s) / f64::from(d) - 0.5)
                            .clamp(0.0, f64::from(s - 1))
                    };
                    let (sx, sy) = (pos(x, w, dw), pos(y, h, dh));
                    for c in 0..4 {
                        let (lo, hi) = if step == 4 { (17., 235.) } else { (-1., 4.) };
                        let value = |dx: u32, dy: u32| {
                            if on(
                                (sx.floor() as u32 + dx).min(w - 1),
                                (sy.floor() as u32 + dy).min(h - 1),
                                c,
                            ) {
                                hi
                            } else {
                                lo
                            }
                        };
                        let blend = |a: f64, b: f64, t: f64| a * (1. - t) + b * t;
                        let expected = blend(
                            blend(value(0, 0), value(1, 0), sx.fract()),
                            blend(value(0, 1), value(1, 1), sx.fract()),
                            sy.fract(),
                        );
                        let offset = (y * mapped.RowPitch + x * step + c * (step / 4)) as usize;
                        let ptr = unsafe { mapped.pData.cast::<u8>().add(offset) };
                        let sample = if step == 4 {
                            f64::from(unsafe { *ptr })
                        } else {
                            let half = unsafe { ptr.cast::<u16>().read_unaligned() };
                            let mant = f64::from(half & 1023) / 1024.;
                            let exp = i32::from((half >> 10) & 31);
                            let v = if exp == 0 {
                                mant * 2f64.powi(-14)
                            } else {
                                (1. + mant) * 2f64.powi(exp - 15)
                            };
                            if half & 0x8000 != 0 { -v } else { v }
                        };
                        let tolerance = if step == 4 { 1.6 } else { 0.035 };
                        assert!(
                            (sample - expected).abs() <= tolerance,
                            "{w}x{h} pixel ({x},{y}) ch {c}: {sample} vs {expected}"
                        );
                    }
                }
            }
            unsafe {
                context.Unmap(&check_texture, 0);
            }
        }
        Ok(())
    }

    #[test]
    fn preview_gpu_pipeline_delivers_smooth_qhd() -> Result<()> {
        use base64::Engine;
        let _timer = crate::window_capture::generated::TimerPeriodGuard::acquire();
        let Ok((device, context)) = crate::window_capture::pool::create_device() else {
            return Ok(());
        };
        let (w, h) = (2560u32, 1440u32);
        let input = texture(&device, (w, h), DXGI_FORMAT_B8G8R8A8_UNORM, 0)?;
        let mut data = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                // Smooth gradient + crisp UI-like blocks (representative of real screen content)
                data[off] = ((x / 10) & 255) as u8;
                data[off + 1] = ((y / 6) & 255) as u8;
                data[off + 2] = if (x / 64 + y / 64) % 2 == 0 { 220 } else { 40 };
                data[off + 3] = 255;
            }
        }
        unsafe {
            context.UpdateSubresource(&input, 0, None, data.as_ptr().cast(), w * 4, 0);
        }
        let mut preview = Preview::new(&device, &context, (w, h), SourcePixels::Bgra8)?;
        assert_eq!(preview.size(), (960, 540));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let encoder = super::super::live::PreviewEncoder::new(tx);
        let mut pacer = super::super::live::PreviewPacer::new(super::super::live::PREVIEW_INTERVAL);
        let started = std::time::Instant::now();
        let mut read_samples = 0u32;
        let mut total_read = std::time::Duration::ZERO;
        while started.elapsed() < std::time::Duration::from_secs(1) {
            let now = std::time::Instant::now();
            let t0 = std::time::Instant::now();
            if let Some((rgba, size)) = preview.poll()? {
                total_read += t0.elapsed();
                read_samples += 1;
                encoder.submit_rgba(rgba, size);
            }
            if !preview.has_pending() && pacer.due(now, true) {
                preview.enqueue(&input)?;
            }
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        drop(encoder);
        let elapsed_s = started.elapsed().as_secs_f64();
        let mut delivered = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let super::super::live::Event::Preview(jpeg) = ev {
                delivered.push(jpeg);
            }
        }
        let fps = delivered.len() as f64 / elapsed_s;
        let avg_read_ms = if read_samples > 0 {
            total_read.as_secs_f64() * 1000.0 / f64::from(read_samples)
        } else {
            0.0
        };
        let first_raw = base64::engine::general_purpose::STANDARD.decode(&delivered[0])?;
        let decoded = image::load_from_memory(&first_raw)?;
        eprintln!(
            "preview GPU pipeline: {}x{} @ {:.1} fps (delivered={}, read_samples={}, avg_readback={:.2} ms, jpeg_b64_len={})",
            decoded.width(),
            decoded.height(),
            fps,
            delivered.len(),
            read_samples,
            avg_read_ms,
            delivered[0].len()
        );
        assert_eq!((decoded.width(), decoded.height()), (960, 540));
        assert!(
            (15.0..=32.0).contains(&fps),
            "expected 15-30 fps preview, got {fps:.1} fps"
        );
        Ok(())
    }

    #[test]
    fn resize_hlsl_shaders_compile() -> Result<()> {
        let source_code = include_str!("resize.hlsl");
        compile_source(source_code, s!("resize.hlsl"), "resize vertex", s!("vs_main"), s!("vs_5_0"))?;
        compile_source(source_code, s!("resize.hlsl"), "resize pixel", s!("ps_main"), s!("ps_5_0"))?;
        compile_source(source_code, s!("resize.hlsl"), "hdr preview pixel", s!("ps_hdr_preview"), s!("ps_5_0"))?;
        Ok(())
    }
}
