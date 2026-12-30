//! Pictures of full range, which FFmpeg gives in formats of their own (`yuvj420p`): they are described by the layout
//! they have, with their range said, and black stays black and white white through a filter and an encoder.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use cibucan::guatiao::Map;
use cibucan::model::{Limit, compare};
use cibucan::unit::{Unit, flags, unit_of_vec};
use cibucan_media::formats::medium;
use cibucan_media::forms::{
    PacketDescription, PictureDescription, PictureLayout, TimeBase, colour::range, framing, layout,
};

use super::super::colour::Colour;
use super::super::parts::{Decode, Encode, Filter, Part};
use super::super::run_part;
use super::{asked, joined, library, put_said, through};

/// One picture of HEVC, 64 by 64, that says full range in its own words: its left half black, its right half white.
const HEVC: &str = "0000000140010c02ffff01600000030080000003000003001e0000040210240000000142010201600000030080\
                    000003000003001e0000a0208105b04021924d2b016e0a0c0a080000030008000003000840000000014401c161\
                    5582a4800000012601acf88e17dfffa43cbe433fea9885bffff0";

const PICTURES: i64 = 8;

fn hevc() -> (Map, Vec<Unit>) {
    let bytes: Vec<u8> = (0..HEVC.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&HEVC[at..at + 2], 16).expect("hex"))
        .collect();
    let packets = PacketDescription {
        codec: "hevc".to_string(),
        medium: medium::PICTURE.to_string(),
        time_base: TimeBase::of(1, 25),
        width: Some(64),
        height: Some(64),
        framing: Some(framing::ANNEX_B.to_string()),
        ..PacketDescription::default()
    };
    let units = (0..PICTURES).map(|at| {
        let mut unit = unit_of_vec(bytes.clone());
        unit.set_place(at, 1);
        unit.set_order(at);
        unit.set_flags(flags::BEGINS);
        unit
    });
    (packets.to_map(), units.collect())
}

/// Pictures of `layout` half black and half white in `said`, by another maker than FFmpeg.
fn made(name: &str, said: &str, from: i64) -> (Map, Vec<Unit>) {
    let mut picture =
        PictureDescription::of(&super::super::test_description(64, 64)).expect("pictures");
    picture.layout = name.to_string();
    picture.range = Some(said.to_string());
    let (black, white) = ends(Some(said));
    let format = super::super::parts::pixel_of(name).expect("a format");
    let units = (from..from + PICTURES).map(|at| {
        let mut frame = ffmpeg_next::frame::Video::new(format, 64, 64);
        for plane in 0..frame.planes() {
            let stride = frame.stride(plane);
            for (at, sample) in frame.data_mut(plane).iter_mut().enumerate() {
                *sample = match (plane, at % stride < 32) {
                    (0, true) => black,
                    (0, false) => white,
                    _ => 128,
                };
            }
        }
        frame.set_pts(Some(at));
        let ours = crate::raw::picture_unit(&mut frame).expect("a unit");
        ours.copy().expect("a copy in memory of its own")
    });
    (picture.to_map(), units.collect())
}

fn mjpeg() -> (Map, Vec<Unit>) {
    let (described, units) = made(layout::YUV420P, range::FULL, 0);
    coded("mjpeg", &described, units)
}

fn coded(encoder: &str, described: &Map, pictures: Vec<Unit>) -> (Map, Vec<Unit>) {
    let mut encode = Encode::new(encoder, true, asked(0, false));
    let (packets, said) =
        run_part(&mut encode, described, pictures).unwrap_or_else(|why| panic!("{encoder}: {why}"));
    (said.expect("described"), packets)
}

fn decoded(described: &Map, packets: Vec<Unit>) -> (Map, Vec<Unit>) {
    let (pictures, said) =
        run_part(&mut Decode::new(None), described, packets).expect("it decodes");
    (said.expect("described"), pictures)
}

/// Black and white as luma of the range said; a picture that says none is shown as one of limited.
fn ends(said: Option<&str>) -> (u8, u8) {
    match said {
        Some(range::FULL) => (0, 255),
        _ => (16, 235),
    }
}

/// Whether every picture's left is black and its right white, by the range `described` says. The edge between them,
/// where a filter or a codec mixes the two, is left out.
fn light(described: &Map, pictures: &[Unit]) -> Result<(), String> {
    let said = PictureDescription::of(described).ok_or("no pictures")?;
    let checked = PictureLayout::of(described).map_err(|why| format!("{why:?}"))?;
    let (black, white) = ends(said.range.as_deref());
    let width = said.width as usize;
    if pictures.is_empty() {
        return Err("no picture came".to_string());
    }
    for (at, picture) in pictures.iter().enumerate() {
        checked.view(picture).map_err(|why| format!("{why:?}"))?;
        let stride = picture.parts()[0].stride as usize;
        let luma = picture.bytes(0).ok_or("not in memory")?;
        let row = &luma[stride * (said.height as usize / 2)..][..width];
        let (left, right) = (row[width / 8], row[width * 7 / 8]);
        if left.abs_diff(black) > 4 || right.abs_diff(white) > 4 {
            return Err(format!(
                "picture {at}, {:?}: {left} for {black}, {right} for {white}",
                said.range
            ));
        }
    }
    Ok(())
}

/// The encoders of H.264 here, and one whose stream has no word for a range.
fn encoders() -> Vec<String> {
    let found = library().found().expect("found");
    let mut names: Vec<String> = found
        .encoders
        .iter()
        .filter(|proven| proven.picture && proven.codec == "h264")
        .map(|proven| proven.name.clone())
        .collect();
    assert!(!names.is_empty(), "an encoder of H.264 here");
    names.push("mpeg2video".to_string());
    names
}

fn exactly(property: &str, value: impl Into<cibucan::guatiao::Value>) -> Limit {
    Limit::new(property, compare::EXACTLY, value)
}

#[test]
fn a_picture_that_says_full_range_is_described_by_the_layout_it_has() {
    cibucan::testing::within(600, || {
        for (what, (described, packets)) in [("hevc", hevc()), ("mjpeg", mjpeg())] {
            let (said, pictures) = decoded(&described, packets);
            let picture = PictureDescription::of(&said).expect("pictures");
            assert_eq!(picture.layout, layout::YUV420P, "{what}");
            assert_eq!(picture.range.as_deref(), Some(range::FULL), "{what}");
            assert_eq!(pictures.len(), PICTURES as usize, "{what}");
            assert_eq!(light(&said, &pictures), Ok(()), "{what}");
        }
    });
}

/// FFmpeg may say the range by the format alone.
#[test]
fn a_format_of_full_range_says_it_where_the_frame_does_not() {
    use ffmpeg_next::format::Pixel;
    for (format, plain) in [
        (Pixel::YUVJ420P, layout::YUV420P),
        (Pixel::YUVJ422P, layout::YUV422P),
        (Pixel::YUVJ444P, layout::YUV444P),
    ] {
        let mut frame = ffmpeg_next::frame::Video::new(format, 64, 64);
        assert_eq!(super::super::parts::layout_of(format), plain);
        assert_eq!(
            Colour::of_frame(&frame).range.as_deref(),
            Some(range::FULL),
            "{plain}"
        );
        frame.set_pts(Some(0));
        let unit = crate::raw::picture_unit(&mut frame).expect("a unit");
        let back = crate::raw::picture_of(unit, Pixel::YUV420P, 64, 64).expect("a picture");
        assert_eq!(super::super::parts::pixel_of(plain), Some(back.format()));
        assert_eq!(back.color_range(), ffmpeg_next::color::Range::JPEG);
    }
}

#[test]
fn full_range_keeps_its_light_through_filters_and_encoders() {
    cibucan::testing::within(600, || {
        let filters = [
            ("as it is", Vec::new()),
            (
                "as a conversion asks",
                alloc::vec![exactly("layout", layout::YUV420P)],
            ),
            ("as NV12", alloc::vec![exactly("layout", layout::NV12)]),
            (
                "larger",
                alloc::vec![exactly("width", 320_u64), exactly("height", 240_u64)],
            ),
        ];
        let mut wrong = Vec::new();
        for (from, (described, packets)) in [
            ("hevc", hevc()),
            ("mjpeg", mjpeg()),
            ("another maker's", made(layout::YUV420P, range::FULL, 0)),
            (
                "another maker's 4:4:4",
                made(layout::YUV444P, range::FULL, 0),
            ),
            ("limited", made(layout::YUV420P, range::LIMITED, 0)),
        ] {
            let (described, pictures) = if PacketDescription::of(&described).is_some() {
                decoded(&described, packets)
            } else {
                (described, packets)
            };
            for (how, holds) in &filters {
                let mut filter = Filter::new(true, holds.clone(), Colour::default());
                let copies = pictures.iter().filter_map(Unit::copy).collect();
                let (filtered, said) = run_part(&mut filter, &described, copies).expect("filtered");
                let said = said.expect("described");
                if let Err(why) = light(&said, &filtered) {
                    wrong.push(format!("{from}, {how}, filtered: {why}"));
                }
                let range = |of: &Map| PictureDescription::of(of).and_then(|picture| picture.range);
                if range(&said) != range(&described) {
                    wrong.push(format!("{from}, {how}, filtered to {:?}", range(&said)));
                }
                for encoder in encoders() {
                    // Some of the systems' take nothing as small as this.
                    if *how != "larger" && encoder != "mpeg2video" && encoder != "libx264" {
                        continue;
                    }
                    let copies = filtered.iter().filter_map(Unit::copy).collect();
                    let (packets, made) = coded(&encoder, &said, copies);
                    let (shown, back) = decoded(&packets, made);
                    if let Err(why) = light(&shown, &back) {
                        wrong.push(format!("{from}, {how}, by {encoder}: {why}"));
                    }
                    let full = |said: Option<String>| said.as_deref() == Some(range::FULL);
                    let packed = PacketDescription::of(&packets).and_then(|packets| packets.range);
                    if full(packed.clone()) != full(range(&shown)) {
                        wrong.push(format!("{from}, {how}, by {encoder}: said {packed:?}"));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    });
}

/// A stream says its range once, when it begins: pictures of the other one are brought to it.
#[test]
fn an_encoder_whose_pictures_change_their_range_keeps_their_light() {
    cibucan::testing::within(600, || {
        for (first, then) in [(range::LIMITED, range::FULL), (range::FULL, range::LIMITED)] {
            for encoder in ["mjpeg", "mpeg2video"] {
                if encoder == "mjpeg" && first == range::LIMITED {
                    continue;
                }
                let mut encode = Encode::new(encoder, true, asked(0, false));
                let mut packets = Vec::new();
                for (said, from) in [(first, 0), (then, PICTURES)] {
                    let (described, units) = made(layout::YUV420P, said, from);
                    encode.described(0, &described).expect("described");
                    for unit in units {
                        assert!(encode.put(0, unit).expect("put").is_none());
                        while let Some(packet) = encode.take(0).expect("taken") {
                            packets.push(packet);
                        }
                    }
                }
                let (rest, _) = put_said(&mut encode, Vec::new()).expect("ended");
                packets.extend(rest);
                assert_eq!(packets.len(), 2 * PICTURES as usize, "{encoder}");
                let described = encode.describe(0).expect("described");
                let (shown, back) = decoded(&described, packets);
                assert_eq!(
                    light(&shown, &back),
                    Ok(()),
                    "{first} then {then}, {encoder}"
                );
            }
        }
    });
}

/// The whole way a file takes, from a container into H.264 in another.
#[test]
fn a_file_of_full_range_becomes_h264_of_the_same_light() {
    cibucan::testing::within(600, || {
        let encoder = super::h264_encoder();
        let encode = format!("encode.{encoder}");
        for (what, container, (described, packets)) in [
            ("hevc", "video/mp2t", hevc()),
            ("mjpeg", "video/x-matroska", mjpeg()),
        ] {
            let file = joined(container, &described, packets).expect("joined");
            let edges = [
                "split",
                "decode",
                "filter.picture",
                encode.as_str(),
                "join.video/mp2t",
            ];
            let holds = alloc::vec![
                exactly("layout", layout::YUV420P),
                exactly("width", 320_u64),
                exactly("height", 240_u64),
            ];
            let made = through(&super::open(&edges, holds), &file).expect("converted");
            let (described, packets) = super::tracks_of(&made.bytes).remove(0);
            let (shown, back) = decoded(&described, packets);
            assert_eq!(light(&shown, &back), Ok(()), "{what} by {encoder}");
        }
    });
}
