//! Measure completed transfers of synthetic video surfaces on the two Windows adapters.
#![cfg(all(windows, feature = "windows-capture"))]

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use windows::{
    Win32::Foundation::HMODULE,
    Win32::Graphics::{Direct3D::D3D_DRIVER_TYPE_UNKNOWN, Direct3D11::*, Dxgi::Common::*, Dxgi::*},
    core::Interface,
};

const W: u32 = 3840;
const H: u32 = 2160;
const SAMPLES: usize = 120;

struct Adapter {
    name: String,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    done: ID3D11Query,
}

impl Adapter {
    fn open(vendor: u32) -> Result<Self> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
        for i in 0.. {
            let adapter = match unsafe { factory.EnumAdapters1(i) } {
                Ok(a) => a,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e.into()),
            };
            let desc = unsafe { adapter.GetDesc1()? };
            if desc.VendorId != vendor || desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let end = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..end]);
            let mut device = None;
            let mut context = None;
            unsafe {
                D3D11CreateDevice(
                    &adapter.cast::<IDXGIAdapter>()?,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )?;
            }
            let device = device.context("missing D3D11 device")?;
            let mut query = None;
            unsafe {
                device.CreateQuery(
                    &D3D11_QUERY_DESC {
                        Query: D3D11_QUERY_EVENT,
                        MiscFlags: 0,
                    },
                    Some(&mut query),
                )?;
            }
            return Ok(Self {
                name,
                device,
                context: context.context("missing D3D11 context")?,
                done: query.context("missing GPU event query")?,
            });
        }
        bail!("hardware adapter with PCI vendor {vendor:#06x} unavailable")
    }

    fn texture(&self, format: DXGI_FORMAT, staging: bool) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: W,
            Height: H,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: if staging {
                D3D11_USAGE_STAGING
            } else {
                D3D11_USAGE_DEFAULT
            },
            CPUAccessFlags: if staging {
                D3D11_CPU_ACCESS_READ.0 as u32
            } else {
                0
            },
            ..Default::default()
        };
        let mut texture = None;
        unsafe {
            self.device
                .CreateTexture2D(&desc, None, Some(&mut texture))?;
        }
        texture.context("missing planar texture")
    }

    fn finish(&self) -> Result<()> {
        let started = Instant::now();
        unsafe {
            self.context.End(&self.done);
            self.context.Flush();
            let mut signaled = 0u32;
            while signaled == 0 {
                self.context.GetData(
                    &self.done,
                    Some((&raw mut signaled).cast()),
                    4,
                    D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
                )?;
                ensure!(
                    started.elapsed() < Duration::from_secs(5),
                    "timed out waiting for {}",
                    self.name
                );
                std::thread::yield_now();
            }
        }
        Ok(())
    }

    fn read<T>(
        &self,
        source: &ID3D11Texture2D,
        staging: &ID3D11Texture2D,
        f: impl FnOnce(&D3D11_MAPPED_SUBRESOURCE) -> Result<T>,
    ) -> Result<T> {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.context.CopyResource(staging, source);
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        }
        let result = f(&mapped);
        unsafe {
            self.context.Unmap(staging, 0);
        }
        result
    }
}

fn distribution(mut samples: Vec<u64>) -> Value {
    samples.sort_unstable();
    let pct = |p: usize| samples[(p * samples.len()).div_ceil(100) - 1];
    json!({"p50_us":pct(50), "p95_us":pct(95), "p99_us":pct(99), "max_us":samples.last()})
}

fn measure(
    source: &Adapter,
    target: &Adapter,
    format: DXGI_FORMAT,
    pixel_bytes: u32,
    local: bool,
) -> Result<Value> {
    let row_bytes = W * pixel_bytes;
    let size = (row_bytes * H * 3 / 2) as usize;
    let mut fixtures = Vec::new();
    for seed in [17u32, 95, 177, 213] {
        let texture = source.texture(format, false)?;
        // Four distinct, incompressible inputs make the copy and pitch checks observable.
        let mut state = seed;
        let mut bytes = vec![0; size];
        for block in bytes.chunks_exact_mut(4) {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let word = if pixel_bytes == 2 {
                state & 0xffc0ffc0
            } else {
                state
            };
            block.copy_from_slice(&word.to_le_bytes());
        }
        unsafe {
            source.context.UpdateSubresource(
                &texture,
                0,
                None,
                bytes.as_ptr().cast(),
                row_bytes,
                0,
            );
        }
        fixtures.push((texture, bytes));
    }
    let source_read = source.texture(format, true)?;
    let output = target.texture(format, false)?;
    let verify = target.texture(format, true)?;
    source.finish()?;
    let mut download = Vec::new();
    let mut upload = Vec::new();
    let mut duration = Vec::new();
    for i in 0..SAMPLES + 8 {
        let (input, bytes) = &fixtures[i % fixtures.len()];
        let start = Instant::now();
        let mut mapped_at = start;
        if local {
            unsafe {
                target.context.CopyResource(&output, input);
            }
        } else {
            source.read(input, &source_read, |mapped| {
                mapped_at = Instant::now();
                ensure!(
                    !mapped.pData.is_null() && mapped.RowPitch >= row_bytes,
                    "invalid source pitch"
                );
                unsafe {
                    target.context.UpdateSubresource(
                        &output,
                        0,
                        None,
                        mapped.pData,
                        mapped.RowPitch,
                        0,
                    );
                }
                Ok(())
            })?;
        }
        target.finish()?;
        let finished = Instant::now();
        if i >= 8 {
            duration.push((finished - start).as_micros() as u64);
            if !local {
                download.push((mapped_at - start).as_micros() as u64);
                upload.push((finished - mapped_at).as_micros() as u64);
            }
        }
        // Check all four images before timing. Verification copies never enter the sample.
        if i < fixtures.len() {
            target.read(&output, &verify, |mapped| {
                ensure!(
                    !mapped.pData.is_null() && mapped.RowPitch >= row_bytes,
                    "invalid destination pitch"
                );
                for (row, expected) in bytes.chunks_exact(row_bytes as usize).enumerate() {
                    let actual = unsafe {
                        std::slice::from_raw_parts(
                            mapped
                                .pData
                                .cast::<u8>()
                                .add(row * mapped.RowPitch as usize),
                            expected.len(),
                        )
                    };
                    ensure!(
                        actual == expected,
                        "copy mismatch on row {row} of image {i}"
                    );
                }
                Ok(())
            })?;
        }
    }
    Ok(
        json!({"source":source.name, "destination":target.name, "format":if pixel_bytes == 2 {"P010"} else {"NV12"},
        "route":if local {"local_gpu_copy"} else {"source_readback_then_destination_upload"},
        "payload_bytes":size, "measured_transfers":duration.len(), "verified_patterns":fixtures.len(),
        "complete":distribution(duration), "source_readback":(!local).then(||distribution(download)),
        "destination_upload_and_completion":(!local).then(||distribution(upload))}),
    )
}

#[test]
#[ignore = "requires both NVIDIA and Intel D3D11 hardware adapters, run in isolation"]
fn transfer_generated_4k_surfaces() -> Result<()> {
    let nvidia = Adapter::open(0x10de)?;
    let intel = Adapter::open(0x8086)?;
    let mut rows = Vec::new();
    for (format, bytes) in [(DXGI_FORMAT_NV12, 1), (DXGI_FORMAT_P010, 2)] {
        rows.push(measure(&nvidia, &nvidia, format, bytes, true)?);
        rows.push(measure(&intel, &intel, format, bytes, true)?);
        rows.push(measure(&nvidia, &intel, format, bytes, false)?);
    }
    println!("adapter_copy={}", serde_json::to_string(&rows)?);
    Ok(())
}
