//! How a join writes: a track that never shows, times that go back or are not there, a clock it does not begin,
//! fragments, and a transport stream's tables again and again.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::time::Duration;

use cibucan::guatiao::Map;
use cibucan::unit::{Unit, flags, unit_of_vec};
use cibucan_media::forms::PacketDescription;

use super::super::parts::{Join, Part, Writing};
use super::super::sample::{self, Sample};
use super::{library, tracks_of};

/// The tracks of two seconds of a container of `essence`: a picture, then sound.
fn made(essence: &str) -> Vec<(Map, Vec<Unit>)> {
    let bytes = sample::make(library(), &Sample::new(essence, 320, 180)).expect("made");
    let tracks = tracks_of(&bytes);
    assert_eq!(tracks.len(), 2);
    tracks
}

/// Puts each of `units` in its input, and answers the bytes made so far.
fn put(join: &mut Join, input: u32, units: Vec<Unit>) -> Vec<u8> {
    let mut bytes = Vec::new();
    for unit in units {
        let mut unit = Some(unit);
        while let Some(held) = unit.take() {
            unit = join.put(input, held).expect("taken");
            while let Some(made) = join.take(0).expect("given") {
                bytes.extend_from_slice(made.bytes(0).unwrap_or(&[]));
            }
        }
    }
    bytes
}

fn end(join: &mut Join, inputs: u32) -> Vec<u8> {
    for input in 0..inputs {
        join.end(input).expect("ended");
    }
    let mut bytes = Vec::new();
    while let Some(made) = join.take(0).expect("given") {
        bytes.extend_from_slice(made.bytes(0).unwrap_or(&[]));
    }
    bytes
}

fn join(essence: &str, inputs: u32, writing: Writing) -> Join {
    Join::with(essence, inputs, Arc::new(|| {}), writing).expect("a join")
}

#[test]
fn a_track_that_never_shows_is_left_out_and_what_shows_later_is_dropped() {
    let mut tracks = made("video/mp2t");
    let (sound, sounds) = tracks.pop().expect("sound");
    let (picture, pictures) = tracks.pop().expect("a picture");
    let count = sounds.len();
    let mut join = join(
        "video/mp2t",
        2,
        Writing {
            patience: Some((20, Duration::ZERO)),
            prompt: true,
            ..Writing::default()
        },
    );
    join.described(1, &sound).expect("described");
    let mut bytes = put(&mut join, 1, sounds);
    assert!(!bytes.is_empty(), "it began without the picture");
    join.described(0, &picture).expect("passed over");
    bytes.extend(put(&mut join, 0, pictures));
    bytes.extend(end(&mut join, 2));
    let written = tracks_of(&bytes);
    assert_eq!(written.len(), 1, "the sound alone");
    assert_eq!(written[0].1.len(), count);
}

#[test]
fn what_is_written_goes_forward_and_what_has_no_time_is_not_written() {
    // Matroska keeps when a picture is shown and not when it is decoded: read back, only pictures coded in the order
    // they are shown say what order they were written in.
    let bytes = sample::make(
        library(),
        &Sample {
            b_frames: Some(0),
            ..Sample::new("video/mp4", 320, 180)
        },
    )
    .expect("made");
    let mut tracks = tracks_of(&bytes);
    let (_, _) = tracks.pop().expect("sound");
    let (picture, mut pictures) = tracks.pop().expect("a picture");
    // The tenth is at the time of the ninth.
    let (start, order) = (pictures[9].start(), pictures[9].order());
    let length = pictures[10].length();
    pictures[10].set_place(start, length);
    pictures[10].set_order(order);
    let count = pictures.len();
    let mut writes = join("video/x-matroska", 1, Writing::default());
    writes.described(0, &picture).expect("described");
    let mut bytes = put(&mut writes, 0, pictures);
    bytes.extend(end(&mut writes, 1));
    let written = tracks_of(&bytes);
    assert_eq!(written[0].1.len(), count);
    let orders: Vec<i64> = written[0].1.iter().map(Unit::order).collect();
    assert!(
        orders.windows(2).all(|pair| pair[0] < pair[1]),
        "{orders:?}"
    );
}

#[test]
fn an_mp4_on_a_clock_it_does_not_begin_says_its_times_and_drops_what_is_before_zero() {
    let tracks = made("video/mp4");
    let (sound, sounds) = &tracks[1];
    let base = PacketDescription::of(sound).expect("sound").time_base;
    let ticks = |seconds: i64| seconds * i64::from(base.den) / i64::from(base.num);
    let first_at = |move_by: i64| {
        let mut writes = join(
            "audio/mp4",
            1,
            Writing {
                keeps_clock: true,
                fragment_ms: Some(500),
                ..Writing::default()
            },
        );
        writes.described(0, sound).expect("described");
        let units = tracks_of_shares(sounds, move_by);
        let mut bytes = put(&mut writes, 0, units);
        bytes.extend(end(&mut writes, 1));
        let fragments = bytes.windows(4).filter(|four| *four == b"moof").count();
        assert!(
            (3..=6).contains(&fragments),
            "{fragments} fragments of half a second"
        );
        let (said, written) = tracks_of(&bytes).remove(0);
        let base = PacketDescription::of(&said).expect("sound").time_base;
        let first = written.iter().map(Unit::start).min().expect("packets");
        (
            first as f64 * f64::from(base.num) / f64::from(base.den),
            written.len(),
        )
    };
    let (at, whole) = first_at(ticks(3600));
    assert!((at - 3600.0).abs() < 0.1, "{at}");
    // Half a second of it before zero.
    let (at, rest) = first_at(-ticks(1) / 2);
    assert!((0.0..0.1).contains(&at), "{at}");
    assert!(rest < whole, "{rest} of {whole}");
}

/// `units` again, each moved by `by` ticks.
fn tracks_of_shares(units: &[Unit], by: i64) -> Vec<Unit> {
    units
        .iter()
        .map(|unit| {
            let packet = crate::raw::packet_unit(&mut crate::raw::packet_of(unit));
            let mut packet = packet.expect("a packet");
            let (start, order, length) = (unit.start(), unit.order(), unit.length());
            packet.set_place(start + by, length);
            packet.set_order(order + by);
            packet
        })
        .collect()
}

#[test]
fn a_transport_stream_says_what_it_holds_again_and_again() {
    let bytes = sample::make(library(), &Sample::new("video/mp2t", 320, 180)).expect("made");
    let tables = bytes
        .as_chunks::<188>()
        .0
        .iter()
        .filter(|packet| packet[0] == 0x47 && packet[1] & 0x1F == 0 && packet[2] == 0)
        .count();
    // Joined at any moment, its two seconds are told within a fraction of one.
    assert!(tables >= 8, "its table of programmes came {tables} times");
}

#[test]
fn a_picture_that_did_not_show_what_it_is_ends_a_container_that_says_it_first_in_words() {
    let (picture, _) = made("video/mp4").remove(0);
    let mut packets = PacketDescription::of(&picture).expect("packets");
    packets.setup = None;
    let mut writes = join("video/mp4", 1, Writing::default());
    let why = writes
        .described(0, &packets.to_map())
        .expect_err("not written");
    assert!(
        why.message().contains("did not show what it is"),
        "{}",
        why.message()
    );
}

/// `packet` framed by lengths of four bytes, as one that is no IDR picture and has no parameter sets.
fn not_idr(packet: &[u8]) -> Vec<u8> {
    let mut made = Vec::new();
    let mut rest = packet;
    while let Some((length, after)) = rest.split_first_chunk::<4>() {
        let (nal, after) = after.split_at(u32::from_be_bytes(*length) as usize);
        rest = after;
        let first = match nal[0] & 0x1f {
            7 | 8 => continue,
            5 => nal[0] & 0xe0 | 1,
            _ => nal[0],
        };
        made.extend_from_slice(length);
        made.push(first);
        made.extend_from_slice(&nal[1..]);
    }
    made
}

#[test]
fn a_transport_stream_has_the_parameter_sets_wherever_it_can_be_joined() {
    // Films begin groups with pictures that are not IDR: a stream joined there shows nothing without the sets.
    let film = Sample {
        pictures: 150,
        ..Sample::new("video/mp2t", 320, 180)
    };
    let bytes = sample::make(library(), &film).expect("made");
    let file = sample::plain_mp4(&bytes, true).expect("written");
    let (picture, pictures) = tracks_of(&file).swap_remove(0);
    let mut places = 0;
    let units: Vec<Unit> = pictures
        .iter()
        .map(|unit| {
            let bytes = unit.bytes(0).expect("in memory");
            let begins = unit.flags() & flags::BEGINS != 0;
            places += usize::from(begins);
            let mut made = unit_of_vec(if begins {
                not_idr(bytes)
            } else {
                bytes.to_vec()
            });
            made.set_place(unit.start(), unit.length());
            made.set_order(unit.order());
            made.set_flags(unit.flags() & flags::BEGINS);
            made
        })
        .collect();
    assert!(places > 1, "{places}");
    let mut join = join("video/mp2t", 1, Writing::default());
    join.described(0, &picture).expect("described");
    let mut bytes = put(&mut join, 0, units);
    bytes.extend(end(&mut join, 1));
    let (_, written) = tracks_of(&bytes).swap_remove(0);
    assert_eq!(written.len(), pictures.len());
    let with_sets = |unit: &&Unit| {
        let bytes = unit.bytes(0).expect("in memory");
        [7u8, 8].iter().all(|kind| {
            bytes
                .windows(4)
                .any(|at| at[..3] == [0, 0, 1] && at[3] & 0x1f == *kind)
        })
    };
    assert_eq!(written.iter().filter(with_sets).count(), places);
}
