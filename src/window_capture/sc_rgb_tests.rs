use super::*;
use crate::native_video::decoder::hdr::nits_to_pq;
use windows::Win32::Graphics::{
    Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_DEFAULT,
    },
    Dxgi::Common::{DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC},
};

/// Known binary16 bit patterns and their exact linear scRGB values.
const COLORS: [([u16; 4], [f64; 3]); 5] = [
    ([0, 0, 0, 0x3c00], [0., 0., 0.]),
    ([0x3c00; 4], [1., 1., 1.]),
    ([0x4a40, 0x4a40, 0x4a40, 0x3c00], [12.5, 12.5, 12.5]),
    ([0xb800, 0x4000, 0x3400, 0x3c00], [-0.5, 2., 0.25]),
    ([0x4000, 0, 0x3c00, 0x3c00], [2., 0., 1.]),
];

fn color_index(x: usize, y: usize) -> usize {
    // Include a 2x2 chroma block with independently varying RGB samples.
    match (x / 2) % 5 {
        4 => (x % 2) + 2 * (y % 2) + 1,
        band => band,
    }
}

fn reference(x: usize, y: usize) -> [f64; 3] {
    let [r, g, b] = COLORS[color_index(x, y)].1;
    let rgb = [
        0.627404 * r + 0.329282 * g + 0.043314 * b,
        0.069097 * r + 0.919540 * g + 0.011363 * b,
        0.016392 * r + 0.088013 * g + 0.895595 * b,
    ]
    .map(|v| nits_to_pq(80. * v));
    let y = 0.2627 * rgb[0] + 0.6780 * rgb[1] + 0.0593 * rgb[2];
    [
        64. + 876. * y,
        512. + 896. * (rgb[2] - y) / 1.8814,
        512. + 896. * (rgb[0] - y) / 1.4746,
    ]
}

#[test]
#[ignore = "requires CUDA-D3D11 interop and AV1 NVENC"]
fn synthetic_fp16_texture_produces_reference_p010_and_tagged_hdr_av1() -> Result<()> {
    const W: usize = 320;
    const H: usize = 180;
    let pixels: Vec<_> = (0..H)
        .flat_map(|y| (0..W).map(move |x| COLORS[color_index(x, y)].0))
        .collect();
    let (device, context) = pool::create_device()?;
    let mut tex = None;
    unsafe {
        device.CreateTexture2D(
            &D3D11_TEXTURE2D_DESC {
                Width: W as u32,
                Height: H as u32,
                ArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                ..Default::default()
            },
            Some(&D3D11_SUBRESOURCE_DATA {
                pSysMem: pixels.as_ptr().cast(),
                SysMemPitch: (W * 8) as u32,
                SysMemSlicePitch: 0,
            }),
            Some(&mut tex),
        )?;
    }
    let texture = tex.context("no FP16 texture")?;
    let CaptureEncoder {
        mut bridge,
        mut encoder,
    } = CaptureEncoder::new(
        &device,
        &context,
        EncoderConfig {
            width: W as u32,
            height: H as u32,
            fps: 30,
            kbps: 4000,
            gop: 30,
        },
        SourcePixels::ScRgb16,
    )?;
    let stream = encoder.cuda_stream().unwrap_or(std::ptr::null_mut());
    let packet = encoder.encode_surface(true, |dst, pitch| {
        unsafe {
            bridge.convert(&texture, dst, pitch, stream)?;
        }
        let api = mini_cuda::require_driver()?;
        let mut row = [0u16; W];
        for y in 0..(H + H / 2) {
            let code = unsafe {
                (api.cuMemcpyDtoH_v2)(row.as_mut_ptr().cast(), dst + (y * pitch) as u64, W * 2)
            };
            ensure!(code == mini_cuda::CUresult::CUDA_SUCCESS, "readback failed");
            for (x, word) in row.iter().copied().enumerate() {
                let expected = if y < H {
                    reference(x, y)[0]
                } else {
                    let (bx, by) = (x & !1, (y - H) * 2);
                    let channel = 1 + x % 2;
                    [(bx, by), (bx + 1, by), (bx, by + 1), (bx + 1, by + 1)]
                        .into_iter()
                        .map(|(cx, cy)| reference(cx, cy)[channel])
                        .sum::<f64>()
                        / 4.
                };
                assert_eq!(word & 63, 0);
                assert!(
                    (f64::from(word >> 6) - expected).abs() <= 1.,
                    "P010 sample ({x},{y}) was {}, expected {expected}",
                    word >> 6
                );
            }
        }
        Ok(())
    })?;
    let header = crate::av1::SequenceHeader::find(&packet).context("missing sequence header")??;
    assert_eq!(
        (
            header.bit_depth,
            header.color_primaries,
            header.transfer_characteristics,
            header.matrix_coefficients,
            header.full_range
        ),
        (10, 9, 16, 9, false)
    );
    Ok(())
}

#[test]
#[ignore = "requires an interactive Windows session and AV1 NVENC/NVDEC"]
fn generated_window_through_fp16_capture_and_pq_decode() -> Result<()> {
    use super::selected::{CaptureEvent, SelectedSource};
    use crate::native_video::decoder::{Device, HdrOutput};
    let _com = pool::Apartment::enter()?;
    let mut window = generated::GeneratedWindow::new(1, 640, 360)?;
    let mut capture = SelectedSource::from_fixture(&window)?.start_hdr(30)?;
    let mut encoder = capture.encoder(EncoderConfig {
        width: 640,
        height: 360,
        fps: 30,
        kbps: 4000,
        gop: 30,
    })?;
    let mut decoder = Device::prepare()?.open_hdr((640, 360), HdrOutput::Pq)?;
    window.start(Instant::now() + Duration::from_millis(100), 30, 60)?;
    let mut ids = std::collections::BTreeSet::new();
    let end = Instant::now() + Duration::from_secs(4);
    let mut first = true;
    while ids.len() < 5 && Instant::now() < end {
        let CaptureEvent::Frame(frame) = capture.next_frame(Duration::from_millis(100))? else {
            continue;
        };
        let encoded = encoder.encode(&frame, first)?;
        first = false;
        for picture in decoder.decode(&encoded, frame.system_relative_100ns)? {
            let marker = picture.hdr.context("no PQ samples")?.marker;
            // Use the two known opposite bits in the 0xa1 track tag as
            // references. DWM can apply the active display's SDR white level.
            let (high, low) = (marker[0], marker[1]);
            if high.saturating_sub(low) < 60 {
                continue;
            }
            let threshold = (high + low) / 2;
            let bits = marker.map(|v| if v >= threshold { 255 } else { 0 });
            if let Some((1, id)) = checked_marker(&bits) {
                ids.insert(id);
            }
        }
    }
    window.end()?;
    ensure!(
        ids.len() >= 5,
        "expected five distinct source IDs in decoded FP16 capture, got {ids:?}"
    );
    Ok(())
}
