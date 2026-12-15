//! Offscreen shader, CUDA interop and bitstream checks. No HWND or capture API.
use super::{CaptureEncoder, SourcePixels, pool, replay_pacer, resize::Retained, texture};
use crate::native_video::encoder::{EncoderConfig, NativeCodec};
use anyhow::{Context, Result, ensure};
use std::{
    io::Write,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use windows::Win32::Graphics::{
    Direct3D11::{D3D11_BIND_RENDER_TARGET, D3D11_USAGE_DEFAULT},
    Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
};

#[test]
#[ignore = "offscreen D3D11, CUDA, H.26x NVENC and ffmpeg"]
fn synthetic_bgra_retains_and_scales_through_nvenc() -> Result<()> {
    let (device, context) = pool::create_device()?;
    let size = (2560, 1440);
    let desc = texture::tex2d(
        size.0,
        size.1,
        DXGI_FORMAT_B8G8R8A8_UNORM,
        D3D11_USAGE_DEFAULT,
        D3D11_BIND_RENDER_TARGET.0 as u32,
        0,
    );
    let mut surface = None;
    // SAFETY: single-layer BGRA8 render target on this test's device.
    unsafe {
        device.CreateTexture2D(&desc, None, Some(&mut surface))?;
    }
    let input = surface.context("offscreen surface")?;
    let mut target = None;
    unsafe {
        device.CreateRenderTargetView(&input, None, Some(&mut target))?;
    }
    let target = target.context("render-target view")?;
    let pace = replay_pacer();
    for (codec, fmt) in [(NativeCodec::H264, "h264"), (NativeCodec::Hevc, "hevc")] {
        for (width, height) in [size, (1920, 1080)] {
            let config = EncoderConfig {
                width,
                height,
                fps: 60,
                kbps: 18000,
                gop: 60,
            };
            let mut retained = Retained::new(
                &device,
                &context,
                size,
                (width, height),
                SourcePixels::Bgra8,
            )?;
            let mut enc =
                CaptureEncoder::with_codec(&device, &context, config, SourcePixels::Bgra8, codec)?;
            let minimum = enc.encoder().minimum_size();
            eprintln!("{fmt} NVENC minimum {minimum:?}");
            let tiny = (minimum.0.saturating_sub(1), 40);
            assert!(!super::share::resize_fits(tiny, height as u16, minimum));
            assert!(super::share::resize_fits(size, height as u16, minimum));
            let mut times = Vec::new();
            let mut data = Vec::new();
            let mut luma = Vec::new();
            let mut value = 0.;
            let start = Instant::now();
            for frame in 0..120 {
                pace(start + Duration::from_secs_f64(f64::from(frame) / 60.));
                let at = Instant::now();
                // Exercise both fresh and repeated pictures. Overwrite the
                // source after the copy to catch a stale or aliased texture.
                let window_size = if (50..55).contains(&frame) {
                    tiny
                } else {
                    size
                };
                if frame % 7 != 6 && super::share::resize_fits(window_size, height as u16, minimum)
                {
                    value = [0.1, 0.7, 0.3, 0.9][frame as usize % 4];
                    unsafe {
                        context.ClearRenderTargetView(&target, &[value, value, value, 1.]);
                    }
                    retained.update(&input)?;
                    unsafe {
                        context.ClearRenderTargetView(&target, &[0., 0., 0., 1.]);
                    }
                }
                if frame == 60 {
                    enc.set_bitrate(6000)?;
                }
                let bytes = enc.encode_texture(&retained.texture, frame % 60 == 0, None)?;
                times.push(at.elapsed().as_micros());
                if frame % 60 == 0 {
                    assert!(enc.encoder().last_keyframe());
                }
                data.extend_from_slice(&bytes);
                luma.push((16. + 219. * value).round() as u8);
            }
            times.sort_unstable();
            eprintln!(
                "{fmt} {height}p60 copy/scale+convert+encode p95={} us, max={} us",
                times[113], times[119]
            );
            let mut decoder = Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-xerror",
                    "-threads",
                    "2",
                    "-f",
                    fmt,
                    "-i",
                    "pipe:0",
                    "-vf",
                    "crop=2:2:0:0,extractplanes=y",
                    "-fps_mode",
                    "passthrough",
                    "-f",
                    "rawvideo",
                    "pipe:1",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?;
            let written = decoder.stdin.take().unwrap().write_all(&data);
            let out = decoder.wait_with_output()?;
            written?;
            ensure!(out.status.success(), "decoding {fmt}");
            assert_eq!(out.stdout.len(), 4 * luma.len());
            for (index, (samples, expected)) in out.stdout.chunks_exact(4).zip(luma).enumerate() {
                ensure!(
                    samples.iter().all(|v| v.abs_diff(expected) <= 8),
                    "{fmt} {height}p frame {index}: {samples:?} expected {expected}"
                );
            }
            ensure!(
                times[113] <= 16667,
                "GPU missed the 60 fps processing budget"
            );
        }
    }
    Ok(())
}
