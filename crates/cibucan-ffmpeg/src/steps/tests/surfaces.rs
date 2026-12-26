//! Surfaces that are not Direct3D's: Video Toolbox's pictures are `cvpixelbuffer` as `cibucan-media` defines it, with
//! the `CVPixelBufferRef` in part 0; every other device's are `ffmpeg.<device>`, never a kind `surface` defines.

use cibucan::unit::buffer;
use ffmpeg_next::format::Pixel;

use super::super::{DEVICES, FFMPEG_SURFACE, surface_of};
use crate::raw;

#[test]
fn a_device_s_pictures_are_named_by_the_kind_they_are() {
    assert_eq!(surface_of("d3d11va"), cibucan_media::surface::D3D11.name);
    assert_eq!(
        surface_of("videotoolbox"),
        cibucan_media::surface::CVPIXELBUFFER.name
    );
    assert_eq!(surface_of("mediacodec"), "ffmpeg.mediacodec");
    for device in DEVICES {
        let surface = surface_of(device);
        let defined = cibucan_media::surface::kind(&surface).is_some();
        assert!(
            defined == matches!(device, "d3d11va" | "videotoolbox"),
            "{device} makes `{surface}`"
        );
        assert!(
            defined || surface.starts_with(FFMPEG_SURFACE),
            "{device} makes `{surface}`"
        );
    }
}

#[test]
fn a_picture_on_a_device_holds_the_object_its_kind_names() {
    let mut texture = [0u8; 4];
    let mut buffer_ref = [0u8; 4];
    let (texture, buffer_ref) = (texture.as_mut_ptr(), buffer_ref.as_mut_ptr());
    let unit_of = |format: Pixel| {
        let mut frame = raw::device_frame_for_test(format, texture, buffer_ref).expect("a frame");
        raw::picture_unit(&mut frame).expect("a unit")
    };
    // Video Toolbox keeps its `CVPixelBufferRef` in `data[3]`; `data[0]` is not it.
    let picture = unit_of(Pixel::VIDEOTOOLBOX);
    assert_eq!(picture.buffer(), buffer::SURFACE);
    assert_eq!(picture.parts()[0].ptr, buffer_ref);
    assert_eq!(picture.parts()[0].offset, 0);
    // Direct3D 11's texture is `data[0]`.
    let picture = unit_of(Pixel::D3D11);
    assert_eq!(picture.parts()[0].ptr, texture);
    // MediaCodec's frames hold its own buffer in `data[3]`, and nothing in `data[0]`.
    let mut frame =
        raw::device_frame_for_test(Pixel::MEDIACODEC, core::ptr::null_mut(), buffer_ref)
            .expect("a frame");
    let picture = raw::picture_unit(&mut frame).expect("a unit");
    assert_eq!(picture.parts()[0].ptr, buffer_ref);
}
