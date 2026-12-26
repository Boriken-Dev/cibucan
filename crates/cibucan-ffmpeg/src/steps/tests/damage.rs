//! A decoder over a broadcast's damage: it goes on from what it can read, and says when it could read nothing.

use alloc::vec::Vec;

use cibucan::unit::{Unit, unit_of_vec};
use cibucan_media::forms::PacketDescription;

use super::super::parts::Decode;
use super::super::run_part;
use super::super::sample::{self, Sample};
use super::{library, tracks_of};

/// Two seconds of MPEG-2, every `every`-th packet of it noise in its place.
fn broadcast(every: usize) -> (cibucan::guatiao::Map, Vec<Unit>) {
    let bytes = sample::make(
        library(),
        &Sample {
            encoder: Some("mpeg2video".into()),
            sound: false,
            ..Sample::new("video/mp2t", 320, 180)
        },
    )
    .expect("made");
    let (described, packets) = tracks_of(&bytes).remove(0);
    let packets = packets
        .into_iter()
        .enumerate()
        .map(|(at, packet)| {
            if at % every != every - 1 {
                return packet;
            }
            let noise = (0..500u32).map(|n| (n * 31 % 251) as u8).collect();
            let mut unit = unit_of_vec(noise);
            unit.set_place(packet.start(), packet.length());
            unit.set_order(packet.order());
            unit
        })
        .collect();
    (described, packets)
}

#[test]
fn what_a_broadcast_damaged_is_passed_over() {
    let (described, packets) = broadcast(10);
    let count = packets.len();
    let mut decode = Decode::new(None).over_damage();
    let (pictures, _) = run_part(&mut decode, &described, packets).expect("it goes on");
    assert!(pictures.len() + 8 >= count, "{} of {count}", pictures.len());
}

#[test]
fn a_track_nothing_of_which_can_be_decoded_fails_in_words() {
    let (described, packets) = broadcast(1);
    let mut decode = Decode::new(None).over_damage();
    let why = run_part(&mut decode, &described, packets).expect_err("nothing was read");
    assert!(why.contains("nothing of a track could be decoded"), "{why}");
}

#[test]
fn a_frame_that_does_not_say_its_time_comes_right_after_the_last() {
    let (described, mut packets) = broadcast(usize::MAX);
    let base = PacketDescription::of(&described)
        .expect("packets")
        .time_base;
    for packet in packets.iter_mut().skip(5) {
        packet.set_place(i64::MIN, 0);
        packet.set_order(i64::MIN);
    }
    let mut decode = Decode::new(None);
    let (pictures, _) = run_part(&mut decode, &described, packets).expect("decoded");
    let apart = i64::from(base.den) / i64::from(base.num) / 25;
    let last: Vec<i64> = pictures
        .iter()
        .rev()
        .take(20)
        .rev()
        .map(Unit::start)
        .collect();
    assert!(
        last.windows(2).all(|pair| pair[1] - pair[0] == apart),
        "{last:?}"
    );
}
