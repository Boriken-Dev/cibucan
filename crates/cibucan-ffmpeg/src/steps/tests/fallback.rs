//! A device left in mid-stream: the decoder goes on in memory, says so in its place, replays every packet it kept,
//! and says the gap when it could not keep them all.

use alloc::string::ToString;
use alloc::sync::Arc;
use alloc::vec::Vec;

use cibucan::unit::{Unit, buffer, flags};
use cibucan_media::forms::{PictureDescription, request};

use super::super::parts::{Decode, Part};
use super::super::sample::{self, Sample};
use super::{library, put_said, tracks_of};

/// The picture track of a sample of 100 pictures, places to begin at 0 and 50.
fn track() -> (cibucan::guatiao::Map, Vec<Unit>) {
    let made = sample::make(
        library(),
        &Sample {
            pictures: 100,
            sound: false,
            ..Sample::new("video/mp4", 640, 360)
        },
    )
    .expect("a sample");
    tracks_of(&made).into_iter().next().expect("a track")
}

fn decode_on_device() -> Option<Decode> {
    let Some(device) = library().device("d3d11va") else {
        eprintln!("no device here to leave");
        return None;
    };
    Some(Decode::new(Some((
        Arc::clone(&device),
        "d3d11va".to_string(),
    ))))
}

#[test]
fn a_decoder_of_the_systems_that_gives_nothing_is_left_for_ffmpegs_own() {
    cibucan::testing::within(600, || {
        let made = sample::make(
            library(),
            &Sample {
                pictures: 200,
                sound: false,
                encoder: Some("mpeg2video".to_string()),
                ..Sample::new("video/mp2t", 320, 180)
            },
        )
        .expect("a sample");
        let (described, packets) = tracks_of(&made).into_iter().next().expect("a track");
        // One that opens, takes every packet and gives nothing, with no end said.
        let mut decode = Decode::trying_system(&["mpeg2video"]).over_damage();
        decode.mute_system = true;
        decode.described(0, &described).expect("described");
        // A live input: its end, which would say the same, never comes.
        let mut pictures = Vec::new();
        for packet in packets {
            let mut unit = Some(packet);
            while let Some(held) = unit.take() {
                unit = decode.put(0, held).expect("put");
                while let Some(picture) = decode.take(0).expect("taken") {
                    pictures.push(picture.start());
                }
            }
        }
        assert!(pictures.len() > 150, "{} pictures", pictures.len());
        assert!(
            pictures.windows(2).all(|pair| pair[0] < pair[1]),
            "from the first on: {pictures:?}"
        );
    });
}

#[test]
fn a_decoder_that_leaves_its_device_replays_every_packet_and_says_the_change() {
    cibucan::testing::within(600, || {
        let Some(mut decode) = decode_on_device() else {
            return;
        };
        let (described, packets) = track();
        decode.fail_at = Some(45);
        decode.described(0, &described).expect("described");
        let (pictures, said) = put_said(&mut decode, packets).expect("decoded");
        let starts: Vec<i64> = pictures.iter().map(Unit::start).collect();
        assert_eq!(pictures.len(), 100, "every picture once: {starts:?}");
        assert!(
            starts.windows(2).all(|pair| pair[0] < pair[1]),
            "{starts:?}"
        );
        assert_eq!(said.len(), 2, "on the device, then in memory");
        let (at, memory) = &said[1];
        let memory = PictureDescription::of(memory).expect("pictures");
        assert_eq!(
            (memory.surface, memory.device, memory.readers),
            (None, None, None)
        );
        assert!(
            pictures[..*at]
                .iter()
                .all(|unit| unit.buffer() == buffer::SURFACE)
        );
        assert!(
            pictures[*at..]
                .iter()
                .all(|unit| unit.buffer() == buffer::MEMORY)
        );
    });
}

#[test]
fn a_decoder_full_when_it_leaves_its_device_loses_no_packet_of_its_replay() {
    cibucan::testing::within(600, || {
        let Some(mut decode) = decode_on_device() else {
            return;
        };
        let (described, packets) = track();
        decode.described(0, &described).expect("described");
        let mut packets = packets.into_iter();
        // Nothing is taken: the part fills, and hands a packet back.
        let mut sent = 0;
        let back = loop {
            let packet = packets.next().expect("a packet");
            match decode.put(0, packet).expect("put") {
                None => sent += 1,
                Some(back) => break back,
            }
        };
        assert!(sent < 45, "full before the next place to begin at: {sent}");
        decode.fail_at = Some(sent);
        let rest: Vec<Unit> = core::iter::once(back).chain(packets).collect();
        let (pictures, said) = put_said(&mut decode, rest).expect("decoded");
        let starts: Vec<i64> = pictures.iter().map(Unit::start).collect();
        assert_eq!(pictures.len(), 100, "every picture once: {starts:?}");
        assert!(
            starts.windows(2).all(|pair| pair[0] < pair[1]),
            "{starts:?}"
        );
        assert!(pictures.iter().all(|unit| unit.flags() & flags::GAP == 0));
        assert_eq!(said.len(), 2, "on the device, then in memory");
    });
}

#[test]
fn a_decoder_that_could_not_keep_every_packet_says_the_gap() {
    cibucan::testing::within(600, || {
        let Some(mut decode) = decode_on_device() else {
            return;
        };
        let (described, packets) = track();
        decode.fail_at = Some(20);
        decode.kept_limit = 5;
        decode.described(0, &described).expect("described");
        let (pictures, _) = put_said(&mut decode, packets).expect("decoded");
        let starts: Vec<i64> = pictures.iter().map(Unit::start).collect();
        assert!(
            starts.windows(2).all(|pair| pair[0] < pair[1]),
            "nothing twice: {starts:?}"
        );
        let gap = pictures
            .iter()
            .position(|unit| unit.flags() & flags::GAP != 0)
            .expect("the gap is said");
        assert!(
            gap > 0 && gap < pictures.len(),
            "{gap} of {}",
            pictures.len()
        );
        assert!(
            pictures[gap].flags() & flags::BEGINS != 0,
            "it begins again at a key"
        );
        assert!(
            decode
                .asking()
                .iter()
                .any(|ask| ask.name == request::KEY_FRAME),
            "and asks for a place to begin at"
        );
    });
}
