//! What a flow of decoded pictures is described as: what its stream states, else what the flow of packets states,
//! else nothing.

use alloc::string::{String, ToString};

use cibucan_media::forms::{PacketDescription, PictureDescription, Visible, detail, layout};
use cibucan_media::{PixelAspect, surface};

use crate::bitstream::Facts;

/// How the pictures lie.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Shape {
    pub width: u32,
    pub height: u32,
    /// The part that is picture, where more was handed on.
    pub visible: Option<Visible>,
    pub ten: bool,
}

/// Where pictures left on a device are, and what may be done with them there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Device {
    pub luid: String,
    pub held: u32,
}

pub(crate) fn pictures(
    packets: &PacketDescription,
    facts: Option<&Facts>,
    shape: Shape,
    device: Option<&Device>,
) -> PictureDescription {
    let none = Facts::default();
    let facts = facts.unwrap_or(&none);
    let stated = |own: Option<&'static str>, carried: &Option<String>| {
        own.map(ToString::to_string).or_else(|| carried.clone())
    };
    PictureDescription {
        width: shape.width,
        height: shape.height,
        layout: if shape.ten {
            layout::P010
        } else {
            layout::NV12
        }
        .to_string(),
        frame_rate: packets.frame_rate,
        interlaced: facts.interlaced,
        surface: device.map(|_| surface::D3D11.name.to_string()),
        time_base: Some(packets.time_base),
        detail: Some(detail::PICTURE.to_string()),
        matrix: stated(facts.matrix, &packets.matrix),
        range: stated(facts.range, &packets.range),
        primaries: stated(facts.primaries, &packets.primaries),
        transfer: stated(facts.transfer, &packets.transfer),
        visible: shape.visible,
        pixel_aspect: facts
            .pixel_aspect
            .map(|(width, height)| PixelAspect { width, height })
            .or(packets.pixel_aspect),
        rotation: packets.rotation,
        alpha: None,
        device: device.map(|device| device.luid.clone()),
        readers: device.map(|_| {
            let readers = [surface::reader::SHADER, surface::reader::VIDEO_PROCESSOR];
            readers.map(ToString::to_string).to_vec()
        }),
        held: device.map(|device| device.held),
        fences: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cibucan_media::forms::colour::{matrix, range};

    const SHAPE: Shape = Shape {
        width: 640,
        height: 360,
        visible: None,
        ten: false,
    };

    #[test]
    fn the_stream_is_believed_first_and_silence_stays_silence() {
        let packets = PacketDescription {
            matrix: Some(matrix::BT601_625.to_string()),
            rotation: Some(90),
            ..PacketDescription::default()
        };
        let quiet = pictures(&packets, None, SHAPE, None);
        assert_eq!(quiet.matrix.as_deref(), Some(matrix::BT601_625));
        assert_eq!(quiet.rotation, Some(90));
        assert_eq!((quiet.range, quiet.pixel_aspect), (None, None));
        assert_eq!((quiet.held, quiet.readers), (None, None));
        let facts = Facts {
            matrix: Some(matrix::BT709),
            range: Some(range::FULL),
            pixel_aspect: Some((4, 3)),
            ..Facts::default()
        };
        let said = pictures(&packets, Some(&facts), SHAPE, None);
        assert_eq!(said.matrix.as_deref(), Some(matrix::BT709));
        assert_eq!(said.range.as_deref(), Some(range::FULL));
        assert_eq!(
            said.pixel_aspect,
            Some(PixelAspect {
                width: 4,
                height: 3
            })
        );
    }

    #[test]
    fn pictures_on_a_device_say_which_and_how_many() {
        let device = Device {
            luid: surface::luid(0, 7),
            held: 10,
        };
        let on = pictures(&PacketDescription::default(), None, SHAPE, Some(&device));
        assert_eq!(on.surface.as_deref(), Some("d3d11"));
        assert_eq!(on.device.as_deref(), Some("luid:0000000000000007"));
        assert_eq!(on.held, Some(10));
        assert_eq!(on.readers.map(|readers| readers.len()), Some(2));
    }
}
