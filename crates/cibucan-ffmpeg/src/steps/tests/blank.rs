//! Black pictures for sound that has none.

use alloc::vec::Vec;

use cibucan::unit::Unit;
use cibucan_media::forms::PictureDescription;

use super::super::parts::{Blank, Part};
use super::super::sample::{self, Sample};
use super::{library, tracks_of};

/// The times, in milliseconds, of the pictures made for `packets`, and how many packets came through.
fn pictures_for(blank: &mut Blank, packets: Vec<Unit>) -> (Vec<i64>, usize) {
    let (mut pictures, mut sound) = (Vec::new(), 0);
    for packet in packets {
        let mut packet = Some(packet);
        while let Some(held) = packet.take() {
            packet = blank.put(0, held).expect("taken");
            while let Some(made) = blank.take(0).expect("made") {
                pictures.push(made.start() / 90);
            }
            while blank.take(1).expect("handed on").is_some() {
                sound += 1;
            }
        }
    }
    (pictures, sound)
}

#[test]
fn sound_alone_is_given_black_pictures_in_its_time_and_goes_through_as_it_came() {
    let bytes = sample::make(
        library(),
        &Sample {
            picture: false,
            ..Sample::new("audio/mp4", 320, 180)
        },
    )
    .expect("made");
    let (described, mut packets) = tracks_of(&bytes).remove(0);
    let count = packets.len();
    // The last ones come an hour later: the pictures begin again there, and none are made for the hour.
    for packet in packets.iter_mut().skip(count - 20) {
        let (start, length) = (packet.start() + 3600 * 48_000, packet.length());
        packet.set_place(start, length);
        packet.set_order(start);
    }
    let first = packets[0].start() * 1000 / 48_000;
    let mut blank = Blank::new();
    blank.described(0, &described).expect("sound");
    assert_eq!(blank.describe(1).as_ref(), Some(&described));
    let said = blank
        .describe(0)
        .and_then(|map| PictureDescription::of(&map))
        .expect("pictures");
    assert_eq!(
        (said.width, said.height, said.frame_rate),
        (1280, 720, Some(5000))
    );
    let (pictures, sound) = pictures_for(&mut blank, packets);
    assert_eq!(sound, count);
    assert_eq!(pictures[0], first);
    let gap = pictures
        .iter()
        .position(|at| *at > 1_000_000)
        .expect("the later ones");
    assert!((7..=9).contains(&gap), "{pictures:?}");
    assert!(
        pictures[..gap]
            .windows(2)
            .all(|pair| pair[1] - pair[0] == 200)
    );
    assert!(pictures.len() - gap <= 4, "{pictures:?}");
    blank.end(0).expect("ended");
    assert!(blank.ended(0) && blank.ended(1));
}
