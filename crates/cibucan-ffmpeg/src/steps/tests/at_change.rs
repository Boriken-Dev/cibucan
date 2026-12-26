//! A filter, an encoder and a join at a change of their input: a filter builds its graph anew, an encoder with its
//! setup in the stream opens anew, and what would write a container that lies is refused.

use alloc::vec::Vec;

use cibucan::guatiao::Map;
use cibucan::model::{Limit, compare};
use cibucan::unit::Unit;
use cibucan_media::forms::PacketDescription;

use super::super::parts::{Join, Part};
use super::{Bytes, drive_said, run_of, size_of, two_sizes};

/// Each size said, with the count of pictures before it.
type Sizes = Vec<(usize, (u32, u32))>;

/// The sizes said by a run of `edges` over the stream of two sizes, each with the count of pictures before it.
fn sizes(edges: &[&str], holds: Vec<Limit>, stream: &[u8]) -> (Vec<Unit>, Sizes) {
    let (units, said) = drive_said(
        run_of(edges, holds),
        Bytes::of(stream).0.into_iter().rev().collect(),
    )
    .expect("ran");
    let said = said.iter().map(|(at, map)| (*at, size_of(map))).collect();
    (units, said)
}

fn bytes_of(units: &[Unit]) -> Vec<u8> {
    units
        .iter()
        .flat_map(|unit| unit.bytes(0).unwrap_or(&[]).iter().copied())
        .collect()
}

#[test]
fn a_filter_builds_its_graph_anew_at_a_new_size_and_says_its_output_only_when_it_differs() {
    cibucan::testing::within(600, || {
        let stream = two_sizes(&super::h264_encoder());
        let (pictures, said) = sizes(
            &["split", "decode", "filter.picture"],
            alloc::vec![Limit::new("width", compare::AT_MOST, 200_u64)],
            &stream,
        );
        assert_eq!(pictures.len(), 100);
        assert_eq!(said, [(0, (200, 150)), (50, (160, 120))]);
        // Held to a size both are scaled to: the graph is new, its output the same, and no change is told.
        let (pictures, said) = sizes(
            &["split", "decode", "filter.picture"],
            alloc::vec![
                Limit::new("width", compare::EXACTLY, 96_u64),
                Limit::new("height", compare::EXACTLY, 64_u64),
            ],
            &stream,
        );
        assert_eq!(pictures.len(), 100);
        assert_eq!(said, [(0, (96, 64))]);
    });
}

#[test]
fn an_encoder_with_its_setup_in_the_stream_opens_anew_at_a_new_size() {
    cibucan::testing::within(600, || {
        let encoder = super::h264_encoder();
        let stream = two_sizes(&encoder);
        let encode = alloc::format!("encode.{encoder}");
        let (chunks, _) = drive_said(
            run_of(&["split", "decode", &encode, "join.video/mp2t"], Vec::new()),
            Bytes::of(&stream).0.into_iter().rev().collect(),
        )
        .expect("converted");
        let made = bytes_of(&chunks);
        let (pictures, said) = sizes(&["split", "decode"], Vec::new(), &made);
        assert_eq!(pictures.len(), 100);
        assert_eq!(said, [(0, (320, 240)), (50, (160, 120))]);
    });
}

#[test]
fn an_encoder_whose_setup_was_said_once_refuses_a_new_size() {
    cibucan::testing::within(600, || {
        let encoder = super::h264_encoder();
        let stream = two_sizes(&encoder);
        let encode = alloc::format!("encode.{encoder}");
        let refused = drive_said(
            run_of(&["split", "decode", &encode, "join.video/mp4"], Vec::new()),
            Bytes::of(&stream).0.into_iter().rev().collect(),
        )
        .expect_err("an MP4 whose head says one size");
        assert!(refused.contains("said once"), "{refused}");
    });
}

#[test]
fn a_join_takes_a_second_description_only_when_what_it_wrote_holds() {
    let track = |codec: &str, width: u32, setup: &[u8]| -> Map {
        PacketDescription {
            codec: codec.into(),
            medium: cibucan_media::formats::medium::PICTURE.into(),
            time_base: cibucan_media::forms::TimeBase::of(1, 90_000),
            setup: Some(cibucan::guatiao::Bytes::from(setup.to_vec())),
            width: Some(width),
            height: Some(240),
            ..PacketDescription::default()
        }
        .to_map()
    };
    // A real setup, so the container's head can be written.
    let mut encode =
        super::super::parts::Encode::new(&super::h264_encoder(), true, super::asked(0, true));
    let pictures = (0..4)
        .filter_map(|at| super::super::test_picture(320, 240, at))
        .collect();
    let (_, described) = super::super::run_part(
        &mut encode,
        &super::super::test_description(320, 240),
        pictures,
    )
    .expect("encoded");
    let described = described.expect("described");
    let setup = PacketDescription::of(&described)
        .and_then(|packets| packets.setup)
        .map(|setup| setup.as_ref().to_vec())
        .unwrap_or_default();
    for (essence, takes_new_size) in [
        ("video/mp4", false),
        ("video/x-matroska", false),
        ("video/mp2t", true),
    ] {
        let mut join = Join::new(essence, 1, alloc::sync::Arc::new(|| {})).expect("a join");
        join.described(0, &track("h264", 320, &setup))
            .expect("first");
        join.described(0, &track("h264", 320, &setup))
            .expect("the same again");
        let new_size = join.described(0, &track("h264", 160, &setup));
        assert_eq!(new_size.is_ok(), takes_new_size, "{essence}");
        if let Err(why) = new_size {
            assert!(cibucan::error::is_unsupported(&why), "{essence}");
        }
        let other = track("hevc", 320, &setup);
        assert!(
            join.described(0, &other).is_err(),
            "{essence}: another codec"
        );
    }
}
