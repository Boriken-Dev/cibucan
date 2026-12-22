//! The forms of pictures and sound, their descriptions, and typed views over a unit checked once per flow.
//!
//! A decoded picture is one unit of form [`PICTURE`], its planes the unit's parts; a block of sound is one unit of
//! [`SAMPLES`]. What is true of every unit of a flow (its size, its layout, its rate) is in the flow's description,
//! read once into a [`PictureLayout`] or a [`SoundLayout`]; after that a view of a unit checks only that its parts
//! are as long as the layout says, and allocates nothing.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use cibucan::Unit;
use cibucan::guatiao::{FromValue, Map, Schema, ToValue, Value};

/// A decoded picture: one unit, a part a plane.
pub const PICTURE: &str = "picture.frame";
/// Decoded sound: a block of samples a unit.
pub const SAMPLES: &str = "sound.samples";
/// Coded pictures or sound: a packet a unit, as a container carries it.
pub const PACKETS: &str = "media.packets";

/// The properties of a picture's description, as limits name them.
pub mod property {
    /// Width in pixels.
    pub const WIDTH: &str = "width";
    /// Height in pixels.
    pub const HEIGHT: &str = "height";
    /// The layout: [`layout`](super::layout).
    pub const LAYOUT: &str = "layout";
}

/// The properties of a bytes flow this crate adds to the core's `type`.
pub mod bytes {
    /// The whole format, with its codecs: `video/mp4; codecs="avc1"`. Text.
    pub const FORMAT: &str = "format";
    /// The format's top-level type: `video`, `audio`, `image`. Text.
    pub const TOP: &str = "top";
}

/// How a picture's pixels are laid out ([`PictureDescription::layout`]).
pub mod layout {
    /// Red, green, blue and alpha, a byte each, in one plane.
    pub const RGBA8: &str = "rgba8";
    /// Red, green and blue, a byte each, in one plane.
    pub const RGB8: &str = "rgb8";
    /// One byte of light, one plane.
    pub const LUMA8: &str = "luma8";
    /// Light, then blue and red difference at half width and half height: three planes.
    pub const YUV420P: &str = "yuv420p";
    /// Light, then blue and red difference interleaved at half width and half height: two planes.
    pub const NV12: &str = "nv12";
}

/// What every picture of a flow is.
#[derive(Debug, Clone, Default, PartialEq, Eq, ToValue, FromValue, Schema)]
pub struct PictureDescription {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// The layout: [`layout`].
    pub layout: String,
    /// Pictures a second, in thousandths, for a moving picture.
    pub frame_rate: Option<u32>,
    /// Whether it is interlaced.
    pub interlaced: Option<bool>,
    /// The surface kind its pictures are on; memory when absent.
    pub surface: Option<String>,
}

impl PictureDescription {
    /// The description as the map a flow carries.
    ///
    /// # Panics
    ///
    /// Never: every field converts.
    pub fn to_map(&self) -> Map {
        let value = self.to_value().expect("a picture's description converts");
        Map::try_from(value).unwrap_or_default()
    }

    /// The description a flow carries, read.
    pub fn of(description: &Map) -> Option<PictureDescription> {
        PictureDescription::from_value(&Value::from(description.clone())).ok()
    }
}

/// One plane of a layout: its share of the picture's width and height, and its bytes a pixel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Plane {
    across: u32,
    down: u32,
    bytes: u32,
}

/// A picture's layout, checked once per flow: then each unit is only measured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PictureLayout {
    /// The flow's description.
    pub description: PictureDescription,
    planes: Vec<(u64, u64)>,
}

/// Why a description or a unit is not a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum NotAPicture {
    /// The description does not read as one.
    Description,
    /// A layout this crate does not know.
    Layout,
    /// The unit's parts are not the layout's planes.
    Parts,
}

impl core::fmt::Display for NotAPicture {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            NotAPicture::Description => "the flow's description is not a picture's",
            NotAPicture::Layout => "a picture layout this build does not know",
            NotAPicture::Parts => "the unit's parts are not the picture's planes",
        })
    }
}

impl core::error::Error for NotAPicture {}

fn planes_of(layout: &str) -> Option<&'static [Plane]> {
    Some(match layout {
        layout::RGBA8 => &[Plane {
            across: 1,
            down: 1,
            bytes: 4,
        }],
        layout::RGB8 => &[Plane {
            across: 1,
            down: 1,
            bytes: 3,
        }],
        layout::LUMA8 => &[Plane {
            across: 1,
            down: 1,
            bytes: 1,
        }],
        layout::YUV420P => &[
            Plane {
                across: 1,
                down: 1,
                bytes: 1,
            },
            Plane {
                across: 2,
                down: 2,
                bytes: 1,
            },
            Plane {
                across: 2,
                down: 2,
                bytes: 1,
            },
        ],
        layout::NV12 => &[
            Plane {
                across: 1,
                down: 1,
                bytes: 1,
            },
            Plane {
                across: 2,
                down: 2,
                bytes: 2,
            },
        ],
        _ => return None,
    })
}

impl PictureLayout {
    /// The layout a flow's description says, checked.
    ///
    /// # Errors
    ///
    /// [`NotAPicture`] when it is not one this crate can view.
    pub fn of(description: &Map) -> Result<PictureLayout, NotAPicture> {
        let description = PictureDescription::of(description).ok_or(NotAPicture::Description)?;
        let planes = planes_of(&description.layout).ok_or(NotAPicture::Layout)?;
        let planes = planes
            .iter()
            .map(|plane| {
                let width = u64::from(description.width.div_ceil(plane.across));
                let height = u64::from(description.height.div_ceil(plane.down));
                (width * u64::from(plane.bytes), height)
            })
            .collect();
        Ok(PictureLayout {
            description,
            planes,
        })
    }

    /// How many planes.
    pub fn plane_count(&self) -> usize {
        self.planes.len()
    }

    /// The fewest bytes a row of plane `at` has, and its rows.
    pub fn plane(&self, at: usize) -> Option<(u64, u64)> {
        self.planes.get(at).copied()
    }

    /// The bytes of a picture with rows packed tight.
    pub fn packed_size(&self) -> u64 {
        self.planes.iter().map(|(row, rows)| row * rows).sum()
    }

    /// `unit` as a picture of this layout, its memory measured; `None` for a unit on a surface.
    ///
    /// # Errors
    ///
    /// [`NotAPicture::Parts`] when its parts are fewer or shorter than the planes.
    pub fn view<'a>(&'a self, unit: &'a Unit) -> Result<Option<PictureView<'a>>, NotAPicture> {
        if unit.buffer() != cibucan::unit::buffer::MEMORY {
            return Ok(None);
        }
        if unit.parts().len() < self.planes.len() {
            return Err(NotAPicture::Parts);
        }
        for (at, (row, rows)) in self.planes.iter().enumerate() {
            let part = unit.parts()[at];
            let stride = if part.stride == 0 { *row } else { part.stride };
            if stride < *row || part.len < stride * rows.saturating_sub(1) + row {
                return Err(NotAPicture::Parts);
            }
        }
        Ok(Some(PictureView { layout: self, unit }))
    }
}

/// One picture, viewed through its flow's layout.
#[derive(Debug, Clone, Copy)]
pub struct PictureView<'a> {
    layout: &'a PictureLayout,
    unit: &'a Unit,
}

impl<'a> PictureView<'a> {
    /// The width in pixels.
    pub fn width(&self) -> u32 {
        self.layout.description.width
    }

    /// The height in pixels.
    pub fn height(&self) -> u32 {
        self.layout.description.height
    }

    /// Plane `at`: its bytes and the bytes from one row to the next.
    pub fn plane(&self, at: usize) -> Option<(&'a [u8], usize)> {
        let (row, _) = self.layout.plane(at)?;
        let bytes = self.unit.bytes(at)?;
        let stride = match self.unit.parts()[at].stride {
            0 => row,
            stride => stride,
        };
        Some((bytes, usize::try_from(stride).ok()?))
    }

    /// Row `y` of plane `at`, without its padding.
    pub fn row(&self, at: usize, y: usize) -> Option<&'a [u8]> {
        let (row, _) = self.layout.plane(at)?;
        let (bytes, stride) = self.plane(at)?;
        let begin = y.checked_mul(stride)?;
        bytes.get(begin..begin.checked_add(usize::try_from(row).ok()?)?)
    }
}

/// What every block of sound of a flow is.
#[derive(Debug, Clone, Default, PartialEq, Eq, ToValue, FromValue, Schema)]
pub struct SoundDescription {
    /// Samples a second.
    pub sample_rate: u32,
    /// Channels.
    pub channels: u32,
    /// Bytes of one sample of one channel: 2 for 16-bit, 4 for 32-bit float.
    pub bytes: u32,
    /// Whether each channel is its own part.
    #[map(default)]
    pub planar: bool,
}

/// A sound's layout, checked once per flow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoundLayout {
    /// The flow's description.
    pub description: SoundDescription,
}

impl SoundLayout {
    /// The layout a flow's description says, checked.
    pub fn of(description: &Map) -> Option<SoundLayout> {
        let description = SoundDescription::from_value(&Value::from(description.clone())).ok()?;
        let fits = description.channels > 0
            && description.bytes > 0
            && (!description.planar || description.channels as usize <= cibucan::unit::MAX_PARTS);
        fits.then_some(SoundLayout { description })
    }

    /// How many frames of samples `unit` holds; `None` when its parts do not fit the layout.
    pub fn frames(&self, unit: &Unit) -> Option<u64> {
        let sound = &self.description;
        if sound.planar {
            let parts = unit.parts();
            if parts.len() < sound.channels as usize {
                return None;
            }
            let len = parts[0].len;
            (len.is_multiple_of(u64::from(sound.bytes))
                && parts[..sound.channels as usize]
                    .iter()
                    .all(|part| part.len == len))
            .then(|| len / u64::from(sound.bytes))
        } else {
            let frame = u64::from(sound.bytes) * u64::from(sound.channels);
            let len = unit.parts().first()?.len;
            (len % frame == 0).then(|| len / frame)
        }
    }
}

/// The text form of a layout name: for a host that shows it.
pub fn layout_name(layout: &PictureLayout) -> String {
    layout.description.layout.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cibucan::unit::unit_of_vec;

    #[test]
    fn a_planar_picture_is_viewed_by_its_flows_layout() {
        let description = PictureDescription {
            width: 4,
            height: 2,
            layout: layout::YUV420P.to_string(),
            ..PictureDescription::default()
        };
        let layout = PictureLayout::of(&description.to_map()).expect("a layout");
        assert_eq!(layout.plane_count(), 3);
        assert_eq!(layout.packed_size(), 8 + 2 + 2);
        let one_part = unit_of_vec(alloc::vec![0; 12]);
        assert_eq!(layout.view(&one_part).err(), Some(NotAPicture::Parts));
        let rgba = PictureDescription {
            width: 2,
            height: 2,
            layout: layout::RGBA8.to_string(),
            ..PictureDescription::default()
        };
        let layout = PictureLayout::of(&rgba.to_map()).expect("a layout");
        let unit = unit_of_vec((0..16).collect());
        let view = layout.view(&unit).expect("fits").expect("memory");
        assert_eq!(view.row(0, 1), Some(&[8u8, 9, 10, 11, 12, 13, 14, 15][..]));
    }

    #[test]
    fn a_layout_nobody_knows_is_refused_once() {
        let odd = PictureDescription {
            width: 1,
            height: 1,
            layout: "acme.secret".to_string(),
            ..PictureDescription::default()
        };
        assert_eq!(
            PictureLayout::of(&odd.to_map()).err(),
            Some(NotAPicture::Layout)
        );
        assert_eq!(
            PictureLayout::of(&Map::new()).err(),
            Some(NotAPicture::Description)
        );
    }

    #[test]
    fn interleaved_sound_counts_its_frames() {
        let sound = SoundDescription {
            sample_rate: 48_000,
            channels: 2,
            bytes: 2,
            planar: false,
        };
        let layout =
            SoundLayout::of(&Map::try_from(sound.to_value().expect("converts")).expect("a map"))
                .expect("a layout");
        assert_eq!(layout.frames(&unit_of_vec(alloc::vec![0; 40])), Some(10));
        assert_eq!(layout.frames(&unit_of_vec(alloc::vec![0; 41])), None);
    }
}
