//! An encoder that took units and gave no packet by its end, or far fewer packets than pictures, fails the run:
//! the chain does not end `Finished` with a file that lies. A stand-in loses the encoder's packets.

use alloc::vec::Vec;

use cibucan::unit::Unit;

use super::super::parts::{Asked, Encode, Part};
use super::super::sample::{self, Sample};
use super::super::{run_part, test_sound, test_sound_description};
use super::{h264_encoder, library, open, through_changed};

/// A film of 50 pictures and no sound, through the processor's H.264 encoder into MP4, its encoder giving only
/// the packets `gives` answers true for.
fn encoded(gives: fn(u64) -> bool) -> Result<usize, alloc::string::String> {
    let made = sample::make(
        library(),
        &Sample {
            sound: false,
            ..Sample::new("video/mp4", 640, 360)
        },
    )
    .expect("a sample");
    let encode = alloc::format!("encode.{}", h264_encoder());
    let edges = ["split", "decode", encode.as_str(), "join.video/mp4"];
    let kept = through_changed(&open(&edges, Vec::new()), &made, |pipeline| {
        pipeline.stand_in(gives);
    })?;
    Ok(super::tracks(&kept.bytes)[0].1)
}

#[test]
fn an_encoder_that_gives_every_packet_ends_the_run() {
    cibucan::testing::within(600, || {
        assert_eq!(encoded(|_| true), Ok(50));
    });
}

#[test]
fn an_encoder_that_took_pictures_and_gave_no_packet_fails_the_run() {
    cibucan::testing::within(600, || {
        let why = encoded(|_| false).expect_err("not finished");
        assert!(
            why.contains("took 50 pictures and gave no packet by its end"),
            "{why}"
        );
    });
}

#[test]
fn an_encoder_that_gave_far_fewer_packets_than_pictures_fails_the_run() {
    cibucan::testing::within(600, || {
        let why = encoded(|n| n % 4 == 0).expect_err("not finished");
        assert!(
            why.contains("took 50 pictures and gave 13 packets"),
            "{why}"
        );
    });
}

#[test]
fn a_sound_encoder_that_gave_no_packet_fails() {
    cibucan::testing::within(600, || {
        let blocks: Vec<Unit> = (0..48).filter_map(test_sound).collect();
        let mut part = Encode::new("aac", false, Asked::default());
        part.stand_in(|_| false);
        let why = run_part(&mut part, &test_sound_description(), blocks).expect_err("failed");
        assert!(
            why.contains("took 48 units of sound and gave no packet by its end"),
            "{why}"
        );
        let blocks: Vec<Unit> = (0..48).filter_map(test_sound).collect();
        let mut part = Encode::new("aac", false, Asked::default());
        let (packets, _) = run_part(&mut part, &test_sound_description(), blocks).expect("encoded");
        assert!(!packets.is_empty());
    });
}
