//! A film marked by its container to be turned: split and decode say it, a filter held to no turn turns the picture,
//! and a join writes the turn when it stays.

use alloc::vec::Vec;

use cibucan::guatiao::Map;
use cibucan::model::{Limit, compare};
use cibucan::unit::Unit;
use cibucan_media::forms::{PacketDescription, PictureDescription};

use super::super::parts::{Encode, picture_graph, turn_now};
use super::{Bytes, asked, drive_said, h264_encoder, joined, run_of, tracks_of};

/// An MP4 of 25 pictures of 320 by 240, to be turned 90 degrees clockwise when shown.
fn marked() -> Vec<u8> {
    let mut picture =
        PictureDescription::of(&super::super::test_description(320, 240)).expect("pictures");
    picture.rotation = Some(90);
    let pictures = (0..25)
        .filter_map(|at| super::super::test_picture(320, 240, at))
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

fn through(edges: &[&str], holds: Vec<Limit>, input: &[u8]) -> (Vec<Unit>, Map) {
    let (units, said) = drive_said(
        run_of(edges, holds),
        Bytes::of(input).0.into_iter().rev().collect(),
    )
    .expect("ran");
    (units, said[0].1.clone())
}

fn first_track(bytes: &[u8]) -> PacketDescription {
    let (track, _) = tracks_of(bytes).into_iter().next().expect("a track");
    PacketDescription::of(&track).expect("packets")
}

fn upright() -> Vec<Limit> {
    alloc::vec![Limit::new("rotation", compare::EXACTLY, 0_u64)]
}

#[test]
fn a_filter_held_to_no_turn_turns_before_it_scales() {
    let turn = turn_now(&upright(), Some(90));
    assert_eq!(turn, 90);
    assert_eq!(turn_now(&upright(), Some(0)), 0);
    assert_eq!(
        turn_now(&[], Some(90)),
        0,
        "no limit: the turn is carried, not made"
    );
    assert_eq!(
        picture_graph(&upright(), 1920, 1080, None, None, turn, None),
        "transpose=clock"
    );
    let mut holds = upright();
    holds.push(Limit::new("width", compare::AT_MOST, 640_u64));
    assert!(
        picture_graph(&holds, 1920, 1080, None, None, turn, None)
            .starts_with("transpose=clock,scale=640:1920"),
        "{}",
        picture_graph(&holds, 1920, 1080, None, None, turn, None)
    );
    assert_eq!(
        picture_graph(&upright(), 1920, 1080, None, None, 180, None),
        "hflip,vflip"
    );
    assert_eq!(
        picture_graph(&upright(), 1920, 1080, None, None, 270, None),
        "transpose=cclock"
    );
}

#[test]
fn a_film_marked_90_is_said_turned_by_a_filter_and_written_again() {
    cibucan::testing::within(600, || {
        let made = marked();
        assert_eq!(first_track(&made).rotation, Some(90), "split");
        let (_, decoded) = through(&["split", "decode"], Vec::new(), &made);
        let decoded = PictureDescription::of(&decoded).expect("pictures");
        assert_eq!(
            (decoded.width, decoded.height, decoded.rotation),
            (320, 240, Some(90))
        );

        let (pictures, filtered) =
            through(&["split", "decode", "filter.picture"], upright(), &made);
        let filtered = PictureDescription::of(&filtered).expect("pictures");
        assert_eq!(pictures.len(), 25);
        assert_eq!(
            (filtered.width, filtered.height, filtered.rotation),
            (240, 320, Some(0)),
            "turned"
        );

        let encode = alloc::format!("encode.{}", h264_encoder());
        let (chunks, _) = through(
            &["split", "decode", &encode, "join.video/mp4"],
            Vec::new(),
            &made,
        );
        let written = first_track(&bytes_of(&chunks));
        assert_eq!(
            (written.width, written.height, written.rotation),
            (Some(320), Some(240), Some(90)),
            "the turn stays"
        );

        let (chunks, _) = through(
            &[
                "split",
                "decode",
                "filter.picture",
                &encode,
                "join.video/mp4",
            ],
            upright(),
            &made,
        );
        let written = first_track(&bytes_of(&chunks));
        assert_eq!((written.width, written.height), (Some(240), Some(320)));
        assert!(
            written.rotation.is_none_or(|turn| turn == 0),
            "{:?}",
            written.rotation
        );
    });
}
