//! A picture's colour between the libraries' frames and a flow's description, both ways: unspecified is absent,
//! absent is unspecified, and nothing is guessed. The usual names are `cibucan-media`'s; any other is the libraries'
//! own.

use alloc::string::{String, ToString};

use cibucan_media::forms::colour::{matrix, primaries, range, transfer};
use cibucan_media::{PacketDescription, PictureDescription};
use ffmpeg::color::{Primaries, Range, Space, TransferCharacteristic};
use ffmpeg::frame;
use ffmpeg_next as ffmpeg;

use crate::raw;

const SPACES: [(Space, &str); 6] = [
    (Space::BT709, matrix::BT709),
    (Space::BT470BG, matrix::BT601_625),
    (Space::SMPTE170M, matrix::BT601_525),
    (Space::BT2020NCL, matrix::BT2020),
    (Space::BT2020CL, matrix::BT2020_CONSTANT),
    (Space::RGB, matrix::RGB),
];
const OTHER_SPACES: [Space; 7] = [
    Space::FCC,
    Space::SMPTE240M,
    Space::YCGCO,
    Space::SMPTE2085,
    Space::ChromaDerivedNCL,
    Space::ChromaDerivedCL,
    Space::ICTCP,
];

const RANGES: [(Range, &str); 2] = [(Range::MPEG, range::LIMITED), (Range::JPEG, range::FULL)];

const PRIMARIES: [(Primaries, &str); 5] = [
    (Primaries::BT709, primaries::BT709),
    (Primaries::BT470BG, primaries::BT601_625),
    (Primaries::SMPTE170M, primaries::BT601_525),
    (Primaries::BT2020, primaries::BT2020),
    (Primaries::SMPTE432, primaries::DISPLAY_P3),
];
const OTHER_PRIMARIES: [Primaries; 6] = [
    Primaries::BT470M,
    Primaries::SMPTE240M,
    Primaries::Film,
    Primaries::SMPTE428,
    Primaries::SMPTE431,
    Primaries::EBU3213,
];

const TRANSFERS: [(TransferCharacteristic, &str); 5] = [
    (TransferCharacteristic::BT709, transfer::BT709),
    (TransferCharacteristic::IEC61966_2_1, transfer::SRGB),
    (TransferCharacteristic::SMPTE2084, transfer::PQ),
    (TransferCharacteristic::ARIB_STD_B67, transfer::HLG),
    (TransferCharacteristic::Linear, transfer::LINEAR),
];
const OTHER_TRANSFERS: [TransferCharacteristic; 11] = [
    TransferCharacteristic::GAMMA22,
    TransferCharacteristic::GAMMA28,
    TransferCharacteristic::SMPTE170M,
    TransferCharacteristic::SMPTE240M,
    TransferCharacteristic::Log,
    TransferCharacteristic::LogSqrt,
    TransferCharacteristic::IEC61966_2_4,
    TransferCharacteristic::BT1361_ECG,
    TransferCharacteristic::BT2020_10,
    TransferCharacteristic::BT2020_12,
    TransferCharacteristic::SMPTE428,
];

/// A name for `value`: ours when it is a usual one, else the libraries'; `None` when unspecified.
fn named<T: Copy + PartialEq>(
    value: T,
    ours: &[(T, &str)],
    name: impl Fn(&T) -> Option<&'static str>,
) -> Option<String> {
    if let Some((_, ours)) = ours.iter().find(|(known, _)| *known == value) {
        return Some((*ours).to_string());
    }
    name(&value).map(ToString::to_string)
}

/// The value a name says: ours, or the libraries' own name of one of `others`.
fn value_of<T: Copy + PartialEq>(
    text: &str,
    ours: &[(T, &str)],
    others: &[T],
    name: impl Fn(&T) -> Option<&'static str>,
) -> Option<T> {
    if let Some((value, _)) = ours.iter().find(|(_, ours)| *ours == text) {
        return Some(*value);
    }
    others
        .iter()
        .chain(ours.iter().map(|(value, _)| value))
        .find(|value| name(value) == Some(text))
        .copied()
}

/// What a picture says of its colour.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Colour {
    pub(crate) matrix: Option<String>,
    pub(crate) range: Option<String>,
    pub(crate) primaries: Option<String>,
    pub(crate) transfer: Option<String>,
}

impl Colour {
    /// What `frame` says, by its format too: FFmpeg has some that are another in full range.
    pub(crate) fn of_frame(frame: &frame::Video) -> Colour {
        let format = raw::surface_layout(frame).unwrap_or(frame.format());
        let range = match raw::plain_of(format) {
            Some(_) => Range::JPEG,
            None => frame.color_range(),
        };
        Colour::of_values(
            frame.color_space(),
            range,
            frame.color_primaries(),
            frame.color_transfer_characteristic(),
        )
    }

    /// What a stream's parameters say.
    pub(crate) fn of_parameters(parameters: &ffmpeg::codec::Parameters) -> Colour {
        let (space, range, primaries, transfer) = raw::parameters_colour(parameters);
        Colour::of_values(space, range, primaries, transfer)
    }

    fn of_values(
        space: Space,
        range: Range,
        primaries: Primaries,
        transfer: TransferCharacteristic,
    ) -> Colour {
        Colour {
            matrix: named(space, &SPACES, Space::name),
            range: named(range, &RANGES, Range::name),
            primaries: named(primaries, &PRIMARIES, Primaries::name),
            transfer: named(transfer, &TRANSFERS, TransferCharacteristic::name),
        }
    }

    /// Writes itself into `packets`.
    pub(crate) fn into_packets(self, packets: &mut PacketDescription) {
        packets.matrix = self.matrix;
        packets.range = self.range;
        packets.primaries = self.primaries;
        packets.transfer = self.transfer;
    }

    /// Says `range` in place of what it said.
    pub(crate) fn set_range(&mut self, range: Range) {
        self.range = named(range, &RANGES, Range::name);
    }

    /// What `picture` says.
    pub(crate) fn of(picture: &PictureDescription) -> Colour {
        Colour {
            matrix: picture.matrix.clone(),
            range: picture.range.clone(),
            primaries: picture.primaries.clone(),
            transfer: picture.transfer.clone(),
        }
    }

    /// Writes itself into `picture`.
    pub(crate) fn into_description(self, picture: &mut PictureDescription) {
        picture.matrix = self.matrix;
        picture.range = self.range;
        picture.primaries = self.primaries;
        picture.transfer = self.transfer;
    }

    /// Each it does not say, from `fallback`.
    #[must_use]
    pub(crate) fn or(self, fallback: &Colour) -> Colour {
        Colour {
            matrix: self.matrix.or_else(|| fallback.matrix.clone()),
            range: self.range.or_else(|| fallback.range.clone()),
            primaries: self.primaries.or_else(|| fallback.primaries.clone()),
            transfer: self.transfer.or_else(|| fallback.transfer.clone()),
        }
    }

    /// Sets on `frame` what it says; what it does not say is left unspecified.
    pub(crate) fn onto(&self, frame: &mut frame::Video) {
        let space = self
            .matrix
            .as_deref()
            .and_then(|name| value_of(name, &SPACES, &OTHER_SPACES, Space::name));
        frame.set_color_space(space.unwrap_or(Space::Unspecified));
        let range = self
            .range
            .as_deref()
            .and_then(|name| value_of(name, &RANGES, &[], Range::name));
        frame.set_color_range(range.unwrap_or(Range::Unspecified));
        let primaries = self
            .primaries
            .as_deref()
            .and_then(|name| value_of(name, &PRIMARIES, &OTHER_PRIMARIES, Primaries::name));
        frame.set_color_primaries(primaries.unwrap_or(Primaries::Unspecified));
        let transfer = self.transfer.as_deref().and_then(|name| {
            value_of(
                name,
                &TRANSFERS,
                &OTHER_TRANSFERS,
                TransferCharacteristic::name,
            )
        });
        frame.set_color_transfer_characteristic(
            transfer.unwrap_or(TransferCharacteristic::Unspecified),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_goes_both_ways_and_unspecified_stays_absent() {
        let mut frame = frame::Video::new(ffmpeg::format::Pixel::YUV420P, 16, 16);
        assert_eq!(
            Colour::of_frame(&frame),
            Colour::default(),
            "nothing is guessed"
        );
        let stated = Colour {
            matrix: Some(matrix::BT601_525.to_string()),
            range: Some(range::LIMITED.to_string()),
            primaries: Some(primaries::BT2020.to_string()),
            transfer: Some(transfer::PQ.to_string()),
        };
        stated.onto(&mut frame);
        assert_eq!(frame.color_space(), Space::SMPTE170M);
        assert_eq!(Colour::of_frame(&frame), stated);
        let other = Colour {
            matrix: Some("ycgco".to_string()),
            ..Colour::default()
        };
        other.onto(&mut frame);
        assert_eq!(frame.color_space(), Space::YCGCO, "the libraries' own name");
        assert_eq!(frame.color_range(), Range::Unspecified);
        assert_eq!(Colour::of_frame(&frame), other);
    }
}
