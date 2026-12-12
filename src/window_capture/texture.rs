//! One D3D11 texture description for the capture, presentation and resize
//! paths: a single 2D texture, one mip level, no multisampling, no misc flags.
use windows::Win32::Graphics::{
    Direct3D11::{D3D11_TEXTURE2D_DESC, D3D11_USAGE},
    Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC},
};

/// A `width` x `height` texture of `format` with the given usage, bind
/// flags and CPU access flags.
pub(crate) fn tex2d(
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    usage: D3D11_USAGE,
    bind: u32,
    cpu: u32,
) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    }
}
