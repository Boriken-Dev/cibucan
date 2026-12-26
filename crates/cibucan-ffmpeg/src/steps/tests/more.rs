//! More of the same kinds: a queue that waited on itself (a track far ahead of the other), a value from a stream
//! trusted without a check (an average rate), and a unit's place a holder moved that the libraries did not see.

use alloc::vec::Vec;

use cibucan::unit::Unit;
use cibucan_media::forms::PacketDescription;

use super::super::parts::{Decode, Part};
use super::super::sample::{self, Sample};
use super::{Bytes, drive_said, h264_encoder, library, put_said, run_of, tracks_of};

#[test]
fn sixty_seconds_of_sound_before_the_first_picture_wait_in_the_join_and_go_through() {
    cibucan::testing::within(300, || {
        let made = sample::make(
            library(),
            &Sample {
                pictures: 50,
                sound_lead: 60,
                ..Sample::new("video/mp2t", 320, 240)
            },
        )
        .expect("a sample");
        // Its head was read before any picture came: no size and no rate are said rather than wrong ones.
        let (track, _) = tracks_of(&made).into_iter().next().expect("pictures");
        let said = PacketDescription::of(&track).expect("packets");
        assert!(
            said.frame_rate.is_none_or(|rate| rate <= 1_000_000),
            "{said:?}"
        );
        assert_ne!(said.width, Some(0));
        let encode = alloc::format!("encode.{}", h264_encoder());
        let (chunks, _) = drive_said(
            run_of(
                &["split", "decode", &encode, "join2.video/mp2t"],
                Vec::new(),
            ),
            Bytes::of(&made).0.into_iter().rev().collect(),
        )
        .expect("converted");
        let bytes: Vec<u8> = chunks
            .iter()
            .flat_map(|unit| unit.bytes(0).unwrap_or(&[]).iter().copied())
            .collect();
        let tracks = tracks_of(&bytes);
        assert_eq!(tracks.len(), 2, "pictures and sound");
        assert_eq!(tracks[0].1.len(), 50, "every picture");
        let sound = &tracks[1].1;
        let described = PacketDescription::of(&tracks[1].0).expect("sound");
        let seconds = (sound.last().map_or(0, Unit::start) - sound[0].start())
            * i64::from(described.time_base.num)
            / i64::from(described.time_base.den.max(1));
        assert!(
            seconds >= 61,
            "the whole lead and the pictures' time: {seconds} s"
        );
    });
}

#[test]
fn a_steady_rate_is_said_exactly_when_the_average_is_near_it() {
    cibucan::testing::within(300, || {
        let made = sample::make(library(), &Sample::new("video/mp4", 320, 240)).expect("a sample");
        let (track, _) = tracks_of(&made).into_iter().next().expect("a track");
        let packets = PacketDescription::of(&track).expect("packets");
        assert_eq!(packets.frame_rate, Some(25_000));
    });
}

#[test]
fn a_packet_whose_place_was_moved_is_decoded_where_it_now_is() {
    cibucan::testing::within(300, || {
        let made = sample::make(
            library(),
            &Sample {
                sound: false,
                ..Sample::new("video/mp4", 320, 240)
            },
        )
        .expect("a sample");
        let (described, packets) = tracks_of(&made).into_iter().next().expect("a track");
        let first = packets.iter().map(Unit::start).min().expect("packets");
        let moved: Vec<Unit> = packets
            .into_iter()
            .map(|mut packet| {
                let (start, order, length) = (packet.start(), packet.order(), packet.length());
                packet.set_place(start + 1000, length);
                packet.set_order(order + 1000);
                packet
            })
            .collect();
        let mut decode = Decode::new(None);
        decode.described(0, &described).expect("described");
        let (pictures, _) = put_said(&mut decode, moved).expect("decoded");
        assert_eq!(pictures.len(), 50);
        assert_eq!(pictures.iter().map(Unit::start).min(), Some(first + 1000));
    });
}
