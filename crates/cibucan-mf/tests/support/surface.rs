//! Pictures left on a device, read as a receiver would: on the texture's own device, holding its lock around each
//! sequence, and waiting for it with the test's own patience.

use cibucan::Unit;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_RATIONAL, DXGI_SAMPLE_DESC};
use windows::core::Interface;

fn texture_of(unit: &Unit) -> ID3D11Texture2D {
    let part = unit.parts()[0];
    // SAFETY: a `d3d11` unit's part is a texture, which the unit keeps; this counts a reference of its own.
    unsafe {
        ID3D11Texture2D::from_raw_borrowed(&part.ptr.cast())
            .expect("a texture")
            .clone()
    }
}

/// The samples of a picture on a device, light then colour, rows tight: `width` by `height` as described, 8 or 10
/// bits.
pub fn read(unit: &Unit, width: u32, height: u32, ten_bits: bool) -> Vec<u16> {
    let texture = texture_of(unit);
    let slice = unit.parts()[0].offset as u32;
    // SAFETY: every object is of the texture's own device; the mapped rows are read while they are mapped.
    unsafe {
        let device = texture.GetDevice().expect("its device");
        let context = device.GetImmediateContext().expect("its context");
        let guard: ID3D11Multithread = device.cast().expect("its lock");
        assert!(
            guard.GetMultithreadProtected().as_bool(),
            "the device is shared between threads"
        );
        let mut about = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut about);
        let even = (width.next_multiple_of(2), height.next_multiple_of(2));
        assert_eq!((about.Width, about.Height), even, "no larger than it must");
        about.ArraySize = 1;
        about.MipLevels = 1;
        about.SampleDesc = DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        };
        about.Usage = D3D11_USAGE_STAGING;
        about.BindFlags = 0;
        about.MiscFlags = 0;
        about.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut own = None;
        device
            .CreateTexture2D(&about, None, Some(&mut own))
            .expect("a copy");
        let own = own.expect("a copy");
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        guard.Enter();
        context.CopySubresourceRegion(&own, 0, 0, 0, 0, &texture, slice, None);
        let answer = context.Map(&own, 0, D3D11_MAP_READ, 0, Some(&mut mapped));
        guard.Leave();
        answer.expect("readable");
        let bytes = if ten_bits { 2 } else { 1 };
        let mut out = Vec::with_capacity((width * height * 3 / 2) as usize);
        let light = (0..height).map(|row| (row, width));
        let colour = (0..height.div_ceil(2)).map(|row| (about.Height + row, even.0));
        for (row, across) in light.chain(colour) {
            let row = core::slice::from_raw_parts(
                mapped
                    .pData
                    .cast::<u8>()
                    .add(row as usize * mapped.RowPitch as usize),
                across as usize * bytes,
            );
            super::samples(row, ten_bits, &mut out);
        }
        context.Unmap(&own, 0);
        out
    }
}

/// Whether a shader, and whether the device's video processor, can be given the picture as it is.
pub fn readable_by(unit: &Unit) -> (bool, bool) {
    let texture = texture_of(unit);
    let slice = unit.parts()[0].offset as u32;
    // SAFETY: plain calls on the texture's own device; every record outlives the call it is given to.
    unsafe {
        let device = texture.GetDevice().expect("its device");
        let mut about = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut about);
        let light = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8_UNORM,
            ViewDimension: windows::Win32::Graphics::Direct3D::D3D11_SRV_DIMENSION_TEXTURE2DARRAY,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2DArray: D3D11_TEX2D_ARRAY_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                    FirstArraySlice: slice,
                    ArraySize: 1,
                },
            },
        };
        let mut view = None;
        let by_shader = device
            .CreateShaderResourceView(&texture, Some(&light), Some(&mut view))
            .is_ok();
        let video: ID3D11VideoDevice = device.cast().expect("a video device");
        let rate = DXGI_RATIONAL {
            Numerator: 30,
            Denominator: 1,
        };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: about.Width,
            InputHeight: about.Height,
            OutputFrameRate: rate,
            OutputWidth: about.Width,
            OutputHeight: about.Height,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let ways = video
            .CreateVideoProcessorEnumerator(&content)
            .expect("a video processor");
        let input = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: slice,
                },
            },
        };
        let mut view = None;
        let by_processor = video
            .CreateVideoProcessorInputView(&texture, &ways, &input, Some(&mut view))
            .is_ok();
        (by_shader, by_processor)
    }
}
