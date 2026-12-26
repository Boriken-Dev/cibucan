//! The shape of a pixel: a widescreen picture of 720 by 576 at 64:45 is said by split and decode, carried by the
//! encoder and the join, and scaled to a width of 640 in the shape it is shown in.

use alloc::vec::Vec;

use cibucan::guatiao::Map;
use cibucan::model::{Limit, compare};
use cibucan::unit::Unit;
use cibucan_media::forms::{PacketDescription, PictureDescription, PixelAspect};

use super::super::parts::{Encode, picture_graph};
use super::{Bytes, asked, drive_said, h264_encoder, joined, run_of, tracks_of};

const WIDE: PixelAspect = PixelAspect {
    width: 64,
    height: 45,
};

/// An MP4 of 25 pictures of 720 by 576 whose pixels are 64:45.
fn widescreen() -> Vec<u8> {
    let mut picture =
        PictureDescription::of(&super::super::test_description(720, 576)).expect("pictures");
    picture.pixel_aspect = Some(WIDE);
    let pictures = (0..25)
        .filter_map(|at| super::super::test_picture(720, 576, at))
        .collect();
    let mut encode = Encode::new(&h264_encoder(), true, asked(0, true));
    let (packets, described) =
        super::super::run_part(&mut encode, &picture.to_map(), pictures).expect("encoded");
    joined("video/mp4", &described.expect("described"), packets).expect("joined")
}

fn bytes_of(units: &[Unit]) -> Vec<u8> {
    units
        .iter()
        .flat_map(|unit| unit.bytes(0).unwrap_or(&[]).iter().copied())
        .collect()
}

/// What a run of `edges` held to `holds` makes of `input`, and the first description it said.
fn through(edges: &[&str], holds: Vec<Limit>, input: &[u8]) -> (Vec<Unit>, Map) {
    let (units, said) = drive_said(
        run_of(edges, holds),
        Bytes::of(input).0.into_iter().rev().collect(),
    )
    .expect("ran");
    (units, said[0].1.clone())
}

#[test]
fn a_scale_keeps_the_shape_a_picture_is_shown_in() {
    assert_eq!(
        picture_graph(
            &[Limit::new("width", compare::AT_MOST, 640_u64)],
            720,
            576,
            Some(25_000),
            Some((64, 45)),
            0,
            None
        ),
        "scale=640:360,setsar=1"
    );
    // Square pixels scale as they did.
    assert!(
        picture_graph(
            &[Limit::new("width", compare::AT_MOST, 640_u64)],
            1280,
            720,
            None,
            Some((1, 1)),
            0,
            None
        )
        .starts_with("scale=640:720:force_original_aspect_ratio=decrease")
    );
}

#[test]
fn a_widescreen_picture_is_said_carried_and_scaled_in_its_shape() {
    cibucan::testing::within(600, || {
        let made = widescreen();
        // The container says it, and so does the decoder.
        let (track, _) = tracks_of(&made).into_iter().next().expect("a track");
        let packets = PacketDescription::of(&track).expect("packets");
        assert_eq!(packets.pixel_aspect, Some(WIDE), "split");
        let (_, decoded) = through(&["split", "decode"], Vec::new(), &made);
        let decoded = PictureDescription::of(&decoded).expect("pictures");
        assert_eq!(
            (decoded.width, decoded.height, decoded.pixel_aspect),
            (720, 576, Some(WIDE))
        );

        let encode = alloc::format!("encode.{}", h264_encoder());
        // Through an encoder and a join unscaled: the shape stays.
        let (chunks, _) = through(
            &["split", "decode", &encode, "join.video/mp4"],
            Vec::new(),
            &made,
        );
        let (track, _) = tracks_of(&bytes_of(&chunks))
            .into_iter()
            .next()
            .expect("a track");
        let packets = PacketDescription::of(&track).expect("packets");
        assert_eq!(
            (packets.width, packets.height, packets.pixel_aspect),
            (Some(720), Some(576), Some(WIDE)),
            "carried"
        );

        // Scaled to a width of 640: shown 16:9, in square pixels.
        let (chunks, _) = through(
            &[
                "split",
                "decode",
                "filter.picture",
                &encode,
                "join.video/mp4",
            ],
            alloc::vec![Limit::new("width", compare::AT_MOST, 640_u64)],
            &made,
        );
        let (track, _) = tracks_of(&bytes_of(&chunks))
            .into_iter()
            .next()
            .expect("a track");
        let packets = PacketDescription::of(&track).expect("packets");
        assert_eq!(
            (packets.width, packets.height),
            (Some(640), Some(360)),
            "scaled"
        );
        assert!(
            packets
                .pixel_aspect
                .is_none_or(|aspect| aspect.width == aspect.height),
            "{:?}",
            packets.pixel_aspect
        );
    });
}
