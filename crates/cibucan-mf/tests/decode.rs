//! The decoders of the machine the tests run on, driven through the contract: every edge that decodes a codec here is
//! tried, and what is not there is named on the test's output.
//!
//! What a test needs is made while it runs. Coded streams come from the system's encoders and are compared with their
//! source within [`CLOSE`]; streams written by `support::exact` carry plain samples and are compared exactly.
#![cfg(windows)]
#![allow(missing_docs)]

mod support;

use core::time::Duration;

use cibucan::error;
use cibucan::model::{Open, request};
use cibucan::testing::{suite, within};
use cibucan::unit::flags;
use cibucan::{Pool, Unit, readiness};
use cibucan_media::forms::framing;
use cibucan_media::{PacketDescription, PixelAspect, TimeBase};
use cibucan_mf::{HARDWARE, HARDWARE_D3D11, MfConfig, MfStep, SOFTWARE};

use support::drive::{Drive, Shown, decode, difference, edges, lent};
use support::exact::{Exact, boxed_h264, cut};
use support::{Content, Make, Packet, Stream, described, encode, picture, resized, unit_of};

/// The most the mean of a coded picture's samples may be from its source's, of 255: what these encoders lose at the
/// rates asked. The picture after it in the source is always further.
const CLOSE: f64 = 3.0;

const CODECS: [&str; 3] = ["h264", "hevc", "av1"];

/// `make`, or nothing where this machine has no encoder for it, said on the test's output.
fn made(make: Make) -> Option<Stream> {
    match encode(make) {
        Ok(stream) => Some(stream),
        Err(why) => {
            println!("NOT TRIED: a {} stream: {why}", make.codec);
            assert_ne!(make.codec, "h264", "every Windows has an H.264 encoder");
            None
        }
    }
}

fn source(content: Content, width: u32, height: u32, at: usize) -> Vec<u16> {
    let bytes = picture(content, width, height, at);
    bytes.into_iter().map(u16::from).collect()
}

/// That `shown` are the pictures of `stream` in order, whole and close to their source.
fn close(shown: &[Shown], stream: &Stream, edge: &str) {
    let make = stream.make;
    let starts: Vec<i64> = shown.iter().map(|shown| shown.start).collect();
    let all: Vec<i64> = (0..make.pictures as i64).collect();
    assert_eq!(starts, all, "{} by {edge}", make.codec);
    for (at, shown) in shown.iter().enumerate() {
        let own = source(make.content, make.width, make.height, at);
        let far = difference(&shown.samples, &own);
        assert!(far < CLOSE, "{} by {edge}, picture {at}: {far}", make.codec);
        let next = source(make.content, make.width, make.height, at + 1);
        let further = difference(&shown.samples, &next);
        assert!(far < further, "{} by {edge}: not picture {at}", make.codec);
        assert_eq!(shown.length, 1);
        assert_eq!(shown.flags & flags::GAP, 0);
    }
}

fn exact_packets(exact: &Exact) -> PacketDescription {
    PacketDescription {
        codec: exact.codec.to_string(),
        medium: "picture".to_string(),
        time_base: TimeBase::of(1, 25),
        framing: Some(framing::ANNEX_B.to_string()),
        ..PacketDescription::default()
    }
}

fn units(packets: &[Packet]) -> Vec<Unit> {
    packets.iter().map(unit_of).collect()
}

#[test]
fn what_this_machine_decodes() {
    within(60, || {
        let step = MfStep::default();
        for decoder in step.decoders() {
            println!("{decoder:?}");
            assert_eq!(decoder.why.is_some(), decoder.name.is_none());
            assert_eq!(decoder.why.is_some(), decoder.layouts.is_empty());
        }
        assert_eq!(step.decoders().len(), 6, "each codec, each way");
    });
}

#[test]
fn the_contracts_suite_passes_over_every_edge() {
    within(240, || {
        let step = MfStep::default();
        for codec in CODECS {
            // More pictures than a receiver may hold on the device: the run stops there, and goes on.
            let mut make = Make::new(codec, 640, 368, 14);
            make.group = 4;
            make.both_sides = if codec == "h264" { 2 } else { 0 };
            let Some(stream) = made(make) else {
                continue;
            };
            for edge in edges(&step, codec) {
                let open = Open {
                    edges: vec![edge.to_string()],
                    inputs: vec![stream.described()],
                    ..Open::default()
                };
                if let Err(why) = suite(&step, &open, &|| stream.units()) {
                    panic!("{codec} by {edge}: {why}");
                }
                println!("suite: {codec} by {edge}");
            }
        }
    });
}

#[test]
fn every_picture_comes_out_in_order_and_close_to_its_source() {
    within(240, || {
        let step = MfStep::default();
        for codec in CODECS {
            for both_sides in [0, 2] {
                // Coding AV1 from both sides, its encoder cuts pictures in two and gives the parts wrong times.
                if (codec, both_sides) == ("av1", 2) {
                    continue;
                }
                let mut make = Make::new(codec, 640, 368, 40);
                make.both_sides = both_sides;
                let Some(stream) = made(make) else {
                    continue;
                };
                for edge in edges(&step, codec) {
                    let shown = decode(&step, edge, &stream.description(), stream.units());
                    close(&shown.expect("decodes"), &stream, edge);
                }
            }
        }
    });
}

#[test]
fn a_picture_of_1080_lines_is_shown_without_its_padding() {
    within(240, || {
        let step = MfStep::default();
        for codec in CODECS {
            let Some(stream) = made(Make::new(codec, 1920, 1080, 5)) else {
                continue;
            };
            for edge in edges(&step, codec) {
                let shown =
                    decode(&step, edge, &stream.description(), stream.units()).expect("decodes");
                close(&shown, &stream, edge);
                let said = &shown[0].description;
                assert_eq!((said.width, said.height), (1920, 1080), "{codec}");
                assert_eq!(said.visible, None);
            }
        }
    });
}

#[test]
fn a_picture_of_an_odd_size_is_described_as_it_is() {
    within(120, || {
        let step = MfStep::default();
        // Only AV1 has them: H.264 and HEVC cut a 4:2:0 picture by twos.
        let Some(stream) = made(Make::new("av1", 640, 368, 12)) else {
            return;
        };
        let odd = resized(&stream, 639, 367);
        for edge in edges(&step, "av1") {
            let shown = decode(&step, edge, &odd.description(), odd.units()).expect("decodes");
            assert_eq!(shown.len(), 12, "{edge}");
            for (at, shown) in shown.iter().enumerate() {
                let said = &shown.description;
                assert_eq!((said.width, said.height), (639, 367), "{edge}");
                assert_eq!(said.visible, None, "{edge}");
                let own = source(Content::Moving, 640, 368, at);
                let own = cut(&own, (640, 368), (0, 0, 639, 367));
                let far = difference(&shown.samples, &own);
                assert!(far < CLOSE, "{edge}, picture {at}: {far}");
                // Colour a row off is wrong in one row alone, which the mean of all hides: light read as
                // colour is some 50 away.
                let light = 639 * 367;
                for (what, row) in [
                    ("last of light", light - 639..light),
                    ("first of colour", light..light + 640),
                    ("last of colour", own.len() - 640..own.len()),
                ] {
                    let far = difference(&shown.samples[row.clone()], &own[row]);
                    assert!(far < 20.0, "{edge}, picture {at}, {what}: {far}");
                }
            }
        }
    });
}

#[test]
fn a_lent_slot_gets_the_runs_own_picture_and_its_lender_the_memory() {
    within(120, || {
        let step = MfStep::default();
        let stream = made(Make::new("h264", 640, 368, 3)).expect("a stream");
        for edge in edges(&step, "h264") {
            let mut drive = Drive::open(&step, edge, &stream.description()).expect("opens");
            for unit in stream.units() {
                let mut slot = cibucan::Slots::new(1);
                let _ = slot.put(unit);
                drive.run.offer(0, &mut slot).expect("takes");
                assert!(slot.is_empty(), "room for three");
            }
            drive.run.end(0).expect("ends");
            let lenders = Pool::new(3, 640 * 368 * 2);
            let mut slots = lent(&lenders, 3);
            let mut count = 0;
            for _ in 0..1000 {
                count += drive.run.pull(0, &mut slots).expect("gives").count;
                if count == 3 {
                    break;
                }
                assert_eq!(lenders.out(), 3 - count as usize, "{edge}");
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!((count, lenders.out()), (3, 0), "{edge}");
            for at in 0..3 {
                let unit = slots.take().expect("a picture");
                assert_eq!((unit.start(), unit.flags() & flags::LENT), (at, 0));
            }
        }
    });
}

#[test]
fn plain_samples_come_out_exactly_at_8_and_10_bits_cropped_anywhere() {
    within(240, || {
        let step = MfStep::default();
        for (codec, ten_bits) in [("h264", false), ("hevc", false), ("hevc", true)] {
            for shown in [(0, 0, 640, 368), (0, 0, 640, 360), (16, 34, 600, 300)] {
                let exact = Exact {
                    shown,
                    ten_bits,
                    ..Exact::new(codec, 640, 368)
                };
                for edge in edges(&step, codec) {
                    let packets = exact.packets(0, 6);
                    let out = decode(&step, edge, &exact_packets(&exact), units(&packets));
                    if (codec, edge) == ("h264", SOFTWARE) && shown.0 > 0 {
                        // Media Foundation leaves the last columns and rows out: said, not handed on.
                        let why = out.expect_err("not the whole picture");
                        assert!(error::is_unsupported(&why), "{why:?}");
                        continue;
                    }
                    let out = out.unwrap_or_else(|why| panic!("{exact:?} by {edge}: {why:?}"));
                    assert_eq!(out.len(), 6, "{exact:?} by {edge}");
                    for (at, out) in out.iter().enumerate() {
                        assert_eq!(out.start, at as i64);
                        let layout = if ten_bits { "p010" } else { "nv12" };
                        assert_eq!(out.description.layout, layout);
                        assert!(
                            out.samples == exact.shown_picture(at),
                            "{exact:?} by {edge}: picture {at} differs by {}",
                            difference(&out.samples, &exact.shown_picture(at))
                        );
                    }
                }
            }
        }
    });
}

#[test]
fn pictures_on_the_device_outlive_the_decoder_that_made_them() {
    within(240, || {
        let step = MfStep::default();
        for codec in CODECS {
            let large = Make::new(codec, 1280, 720, 6);
            let small = Make {
                width: 640,
                height: 368,
                ..large
            };
            let (Some(large), Some(small)) = (made(large), made(small)) else {
                continue;
            };
            if !edges(&step, codec).contains(&HARDWARE_D3D11) {
                continue;
            }
            // The decoder is made again for the second size while pictures of the first are out and unread.
            let mut packets = large.packets.clone();
            packets.extend(small.packets.iter().map(|packet| Packet {
                start: packet.start + 6,
                order: packet.order + 6,
                ..packet.clone()
            }));
            for _ in 0..6 {
                let mut drive =
                    Drive::open(&step, HARDWARE_D3D11, &large.description()).expect("opens");
                drive.late = Some(Vec::new());
                drive.send(units(&packets)).expect("takes");
                drive.run.end(0).expect("ends");
                let over = |drive: &Drive| drive.late.as_ref().is_some_and(|late| late.len() >= 10);
                let ten = drive.until(Duration::from_secs(10), over).expect("runs");
                assert!(ten, "{codec}: as many as are held");
                let late = drive.late.take().unwrap_or_default();
                drop(drive);
                for (unit, said) in &late {
                    let at = unit.start() as usize;
                    let (width, height) = (said.width, said.height);
                    assert_eq!(width, if at < 6 { 1280 } else { 640 });
                    let own = source(Content::Moving, width, height, at % 6);
                    let far = difference(&support::drive::read(unit, said), &own);
                    assert!(far < CLOSE, "{codec}: picture {at}: {far}");
                }
            }
        }
    });
}

#[test]
fn colour_and_shape_are_what_the_stream_states_and_never_guessed() {
    within(240, || {
        let step = MfStep::default();
        for codec in ["h264", "hevc"] {
            let quiet = Exact::new(codec, 640, 368);
            let range_only = Exact {
                colour: Some((false, None)),
                ..quiet
            };
            let all = Exact {
                colour: Some((true, Some((9, 16, 9)))),
                pixel_aspect: Some((4, 3)),
                ..quiet
            };
            for edge in edges(&step, codec) {
                // One size throughout: only what is stated changes, at the picture it changes at.
                let mut packets = quiet.packets(0, 3);
                packets.extend(range_only.packets(3, 3));
                packets.extend(all.packets(6, 3));
                packets.extend(quiet.packets(9, 2));
                let said = PacketDescription {
                    rotation: Some(90),
                    ..exact_packets(&quiet)
                };
                let out = decode(&step, edge, &said, units(&packets)).expect("decodes");
                assert_eq!(out.len(), 11, "{codec} by {edge}");
                for out in &out {
                    let said = &out.description;
                    let (range, colour, shape) = match out.start {
                        0..3 | 9.. => (None, None, None),
                        3..6 => (Some("limited"), None, None),
                        _ => (Some("full"), Some("bt2020"), Some((4, 3))),
                    };
                    let which = format!("{codec} by {edge}, picture {}", out.start);
                    assert_eq!(said.range.as_deref(), range, "{which}");
                    assert_eq!(said.primaries.as_deref(), colour, "{which}");
                    assert_eq!(said.transfer.as_deref(), colour.map(|_| "pq"), "{which}");
                    let matrix = colour.map(|_| "bt2020-ncl");
                    assert_eq!(said.matrix.as_deref(), matrix, "{which}");
                    let shape = shape.map(|(width, height)| PixelAspect { width, height });
                    assert_eq!(said.pixel_aspect, shape, "{which}");
                    assert_eq!(said.rotation, Some(90));
                    assert_eq!(said.interlaced, Some(false));
                }
            }
        }
    });
}

#[test]
fn what_the_container_states_stands_where_the_stream_is_silent() {
    within(120, || {
        let step = MfStep::default();
        let quiet = Exact::new("h264", 320, 240);
        for edge in edges(&step, "h264") {
            let said = PacketDescription {
                matrix: Some("bt601-625".to_string()),
                pixel_aspect: Some(PixelAspect {
                    width: 16,
                    height: 11,
                }),
                ..exact_packets(&quiet)
            };
            let mut drive = Drive::open(&step, edge, &said).expect("opens");
            drive.send(units(&quiet.packets(0, 2))).expect("takes");
            // The container changes its mind; what was sent before is described as it was.
            let turned = PacketDescription {
                rotation: Some(180),
                ..said.clone()
            };
            drive.run.described(0, &turned.to_map()).expect("takes it");
            drive.send(units(&quiet.packets(2, 2))).expect("takes");
            drive.finish().expect("ends");
            let rotations: Vec<_> = drive
                .out
                .iter()
                .map(|out| out.description.rotation)
                .collect();
            assert_eq!(rotations, [None, None, Some(180), Some(180)], "{edge}");
            let said = &drive.out[0].description;
            assert_eq!(said.matrix.as_deref(), Some("bt601-625"));
            assert_eq!(said.pixel_aspect.map(|shape| shape.width), Some(16));
        }
    });
}

#[test]
fn a_change_of_size_loses_no_picture() {
    within(240, || {
        let step = MfStep::default();
        for codec in CODECS {
            let mut large = Make::new(codec, 1280, 720, 9);
            large.both_sides = if codec == "h264" { 2 } else { 0 };
            let small = Make {
                width: 640,
                height: 368,
                ..large
            };
            let (Some(large), Some(small)) = (made(large), made(small)) else {
                continue;
            };
            let mut all: Vec<Packet> = Vec::new();
            for (at, stream) in [&large, &small, &large].into_iter().enumerate() {
                all.extend(stream.packets.iter().map(|packet| Packet {
                    start: packet.start + at as i64 * 9,
                    order: packet.order + at as i64 * 9,
                    ..packet.clone()
                }));
            }
            for edge in edges(&step, codec) {
                let out = decode(&step, edge, &large.description(), units(&all)).expect("decodes");
                assert_eq!(out.len(), 27, "{codec} by {edge}");
                for (part, stream) in [&large, &small, &large].into_iter().enumerate() {
                    let mut out = out[part * 9..part * 9 + 9].to_vec();
                    for out in &mut out {
                        out.start -= part as i64 * 9;
                    }
                    close(&out, stream, edge);
                }
            }
        }
    });
}

#[test]
fn packets_framed_by_length_decode_with_their_setup_apart() {
    within(120, || {
        let step = MfStep::default();
        let stream = made(Make::new("h264", 640, 368, 25)).expect("made");
        let (setup, packets) = boxed_h264(&stream.packets);
        let said = PacketDescription {
            framing: None,
            setup: Some(setup.into()),
            ..stream.description()
        };
        for edge in edges(&step, "h264") {
            let out = decode(&step, edge, &said, units(&packets)).expect("decodes");
            close(&out, &stream, edge);
        }
        // The same framing with nothing that says so is not guessed at.
        let unsaid = PacketDescription {
            setup: None,
            ..said
        };
        for edge in edges(&step, "h264") {
            let why = decode(&step, edge, &unsaid, units(&packets)).expect_err("refused");
            assert!(why.message().contains("framing"), "{why:?}");
        }
    });
}

#[test]
fn what_is_held_comes_out_when_asked_and_decoding_goes_on() {
    within(240, || {
        let step = MfStep::default();
        for codec in CODECS {
            let Some(stream) = made(Make::new(codec, 640, 368, 30)) else {
                continue;
            };
            for edge in edges(&step, codec) {
                let mut drive = Drive::open(&step, edge, &stream.description()).expect("opens");
                let mut units = stream.units();
                let rest = units.split_off(11);
                drive.send(units).expect("takes");
                drive
                    .run
                    .ask(0, request::GIVE_HELD, &cibucan::guatiao::Value::null())
                    .expect("known");
                let given = drive
                    .until(Duration::from_secs(10), |drive| drive.out.len() == 11)
                    .expect("runs");
                assert!(given, "{codec} by {edge}: {} of 11", drive.out.len());
                assert!(!drive.ended);
                // It goes on: AV1 with the next packet, the others with the next that stands alone, asked for.
                let next = if codec == "av1" { 11 } else { 20 };
                drive.send(rest).expect("takes");
                drive.finish().expect("ends");
                assert_eq!(
                    drive.asked.len(),
                    usize::from(next == 20),
                    "{codec} by {edge}"
                );
                let starts: Vec<i64> = drive.out.iter().map(|out| out.start).collect();
                let expected: Vec<i64> = (0..11).chain(next..30).collect();
                assert_eq!(starts, expected, "{codec} by {edge}");
                for out in &drive.out {
                    let own = source(Content::Moving, 640, 368, out.start as usize);
                    assert!(difference(&out.samples, &own) < CLOSE);
                    let gap = out.flags & flags::GAP != 0;
                    assert_eq!(gap, next == 20 && out.start == 20, "{codec} by {edge}");
                }
            }
        }
    });
}

#[test]
fn after_a_gap_it_asks_for_a_point_to_begin_at_and_waits_for_it() {
    within(120, || {
        let step = MfStep::default();
        for codec in CODECS {
            let Some(stream) = made(Make::new(codec, 640, 368, 30)) else {
                continue;
            };
            let again = stream.packets[14..]
                .iter()
                .find(|packet| packet.begins)
                .expect("another group")
                .start;
            for edge in edges(&step, codec) {
                let mut units = stream.units();
                drop(units.drain(12..14));
                units[12].set_flags(flags::GAP);
                let mut drive = Drive::open(&step, edge, &stream.description()).expect("opens");
                drive.send(units).expect("takes");
                drive.finish().expect("ends");
                let starts: Vec<i64> = drive.out.iter().map(|out| out.start).collect();
                let expected: Vec<i64> = (0..12).chain(again..30).collect();
                assert_eq!(starts, expected, "{codec} by {edge}");
                assert_eq!(drive.asked, ["media.key_frame"], "{codec} by {edge}");
                for out in &drive.out {
                    let own = source(Content::Moving, 640, 368, out.start as usize);
                    assert!(difference(&out.samples, &own) < CLOSE);
                    let gap = out.flags & flags::GAP != 0;
                    assert_eq!(gap, out.start == again, "{codec} by {edge}: {}", out.start);
                }
            }
        }
    });
}

/// Numbers that look like chance and are the same every time.
struct Chance(u64);

impl Chance {
    fn below(&mut self, most: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % most.max(1) as u64) as usize
    }
}

#[test]
fn damaged_packets_end_in_pictures_or_words_never_a_hang() {
    within(300, || {
        let step = MfStep::default();
        for codec in CODECS {
            let Some(stream) = made(Make::new(codec, 320, 240, 24)) else {
                continue;
            };
            // The last group is left whole: whatever came before, a decoder can begin at it.
            let whole = stream.packets.iter().rposition(|packet| packet.begins);
            let whole = whole.expect("a group");
            for edge in edges(&step, codec) {
                let mut failed: Vec<String> = Vec::new();
                for round in 0..12u64 {
                    let mut chance = Chance(0x9E37_79B9 + round * 77 + codec.len() as u64);
                    let mut packets = stream.packets.clone();
                    // AV1's encoder writes its sequence header once: without it nothing can be decoded.
                    for packet in &mut packets[usize::from(codec == "av1")..whole] {
                        let len = packet.bytes.len();
                        match (round % 4, chance.below(3)) {
                            (_, 0) => {}
                            (0, _) => packet.bytes.truncate(chance.below(len)),
                            (1, _) => {
                                for _ in 0..8 {
                                    packet.bytes[chance.below(len)] ^= 1 << chance.below(8);
                                }
                            }
                            (2, _) => packet.bytes.fill_with(|| chance.below(256) as u8),
                            _ => packet.bytes[len / 2..].fill(0),
                        }
                    }
                    let which = format!("{codec} by {edge}, round {round}");
                    match decode(&step, edge, &stream.description(), units(&packets)) {
                        Ok(out) => {
                            for pair in out.windows(2) {
                                assert!(pair[0].start < pair[1].start, "{which}: out of order");
                            }
                            let rest: Vec<&Shown> =
                                out.iter().filter(|out| out.start >= whole as i64).collect();
                            let starts: Vec<i64> = out.iter().map(|out| out.start).collect();
                            assert_eq!(rest.len(), 24 - whole, "{which}: {starts:?}");
                            for out in rest {
                                let own = source(Content::Moving, 320, 240, out.start as usize);
                                let far = difference(&out.samples, &own);
                                assert!(far < CLOSE, "{which}: picture {}: {far}", out.start);
                            }
                            println!("{which}: {} of 24 out", out.len());
                        }
                        Err(why) => failed.push(format!("{which}: {}", why.message())),
                    }
                }
                assert!(failed.is_empty(), "{failed:#?}");
            }
        }
    });
}

#[test]
fn nothing_but_noise_is_refused_in_words() {
    within(120, || {
        let step = MfStep::default();
        for codec in CODECS {
            let said = PacketDescription {
                codec: codec.to_string(),
                medium: "picture".to_string(),
                time_base: TimeBase::of(1, 25),
                framing: (codec != "av1").then(|| framing::ANNEX_B.to_string()),
                ..PacketDescription::default()
            };
            for edge in edges(&step, codec) {
                let mut chance = Chance(5);
                let noise: Vec<Packet> = (0..12)
                    .map(|at| Packet {
                        bytes: (0..500).map(|_| chance.below(256) as u8).collect(),
                        start: at,
                        order: at,
                        begins: at == 0,
                    })
                    .collect();
                let why = decode(&step, edge, &said, units(&noise)).expect_err("nothing in it");
                println!("{codec} by {edge}: {}", why.message());
                assert!(!why.message().is_empty());
            }
        }
    });
}

#[test]
fn a_run_is_dropped_in_any_state_and_its_pictures_outlive_it() {
    within(240, || {
        let step = MfStep::default();
        for codec in CODECS {
            let Some(stream) = made(Make::new(codec, 1280, 720, 20)) else {
                continue;
            };
            for edge in edges(&step, codec) {
                let open = || Drive::open(&step, edge, &stream.description()).expect("opens");
                drop(open());
                for sent in [1, 3, 9, 20] {
                    let mut drive = open();
                    drive.kept = Some(Vec::new());
                    let mut units = stream.units();
                    units.truncate(sent.min(9));
                    drive.send(units).expect("takes");
                    if sent == 20 {
                        drive.finish().expect("ends");
                    }
                    if sent == 3 {
                        drive.run.cancel().expect("cancels");
                        assert_ne!(drive.run.poll().expect("answers") & readiness::ENDED, 0);
                    }
                    let kept = drive.kept.take().unwrap_or_default();
                    let shown = drive.out.clone();
                    drop(drive);
                    // Read again with the run gone, on a thread it never knew.
                    std::thread::spawn(move || {
                        for (unit, shown) in kept.iter().zip(&shown) {
                            let again = support::drive::read(unit, &shown.description);
                            assert!(again == shown.samples, "{} changed", shown.start);
                        }
                        drop(kept);
                    })
                    .join()
                    .expect("readable");
                }
            }
        }
    });
}

#[test]
fn a_receiver_that_holds_too_many_on_the_device_stops_it_and_starts_it_again() {
    within(240, || {
        let step = MfStep::try_from(MfConfig {
            surfaces: 4,
            ..MfConfig::default()
        })
        .expect("a config");
        for codec in CODECS {
            if !edges(&step, codec).contains(&HARDWARE_D3D11) {
                continue;
            }
            let Some(stream) = made(Make::new(codec, 640, 368, 30)) else {
                continue;
            };
            let mut drive =
                Drive::open(&step, HARDWARE_D3D11, &stream.description()).expect("opens");
            drive.kept = Some(Vec::new());
            // As many as it takes unasked; the rest is offered once it moves again.
            let mut units = stream.units().into_iter();
            let mut slot = cibucan::Slots::new(1);
            while !drive
                .until(Duration::from_millis(500), |drive| {
                    drive.kept.as_ref().is_some_and(|kept| kept.len() == 4)
                })
                .expect("runs")
            {
                let _ = slot.put(units.next().expect("four pictures within thirty packets"));
                while !slot.is_empty() {
                    drive.run.offer(0, &mut slot).expect("takes");
                }
            }
            assert_eq!(
                drive.description.as_ref().and_then(|said| said.held),
                Some(4)
            );
            let stays = drive.until(Duration::from_millis(500), |drive| drive.out.len() > 4);
            assert!(!stays.expect("runs"), "{codec}: more than it said");
            // One taken twice is one: it counts until both are given back.
            let mut first = drive.kept.as_mut().expect("kept").remove(0);
            let shared = first.share().expect("shares");
            drop(first);
            let stays = drive.until(Duration::from_millis(300), |drive| drive.out.len() > 4);
            assert!(
                !stays.expect("runs"),
                "{codec}: a shared picture was let go"
            );
            drop(shared);
            drive.kept = None;
            drive.send(units.collect()).expect("takes");
            drive.finish().expect("ends");
            close(&drive.out, &stream, HARDWARE_D3D11);
        }
    });
}

#[test]
fn pictures_on_the_device_are_read_by_those_named() {
    within(120, || {
        let step = MfStep::default();
        for codec in CODECS {
            if !edges(&step, codec).contains(&HARDWARE_D3D11) {
                continue;
            }
            let Some(stream) = made(Make::new(codec, 640, 368, 3)) else {
                continue;
            };
            let mut drive =
                Drive::open(&step, HARDWARE_D3D11, &stream.description()).expect("opens");
            drive.kept = Some(Vec::new());
            drive.send(stream.units()).expect("takes");
            drive.finish().expect("ends");
            let said = drive.description.clone().expect("described");
            let readers = said.readers.expect("named");
            assert!(said.device.expect("named").starts_with("luid:"));
            for unit in drive.kept.iter().flatten() {
                let (shader, processor) = support::surface::readable_by(unit);
                assert_eq!(shader, readers.iter().any(|name| name == "shader"));
                assert_eq!(
                    processor,
                    readers.iter().any(|name| name == "video_processor")
                );
                assert_eq!(unit.detail().len(), 16);
            }
        }
    });
}

#[test]
fn what_cannot_be_decoded_is_refused_with_a_reason() {
    within(120, || {
        let step = MfStep::default();
        let refused = |step: &MfStep, edge: &str, said: &PacketDescription| {
            Drive::open(step, edge, said)
                .map(|_| ())
                .expect_err("refused")
        };
        let h264 = exact_packets(&Exact::new("h264", 640, 368));
        let vp9 = PacketDescription {
            codec: "vp9".to_string(),
            ..h264.clone()
        };
        let why = refused(&step, SOFTWARE, &vp9);
        assert!(error::is_unsupported(&why) && why.message().contains("vp9"));
        // No such adapter: nothing decodes through it, and the processor is not put in its place.
        let elsewhere = MfStep::try_from(MfConfig {
            device: Some("luid:00000000ffffffff".to_string()),
            ..MfConfig::default()
        })
        .expect("a config");
        let why = refused(&elsewhere, HARDWARE, &h264);
        assert!(error::is_unsupported(&why), "{why:?}");
        assert!(why.message().contains("luid:00000000ffffffff"), "{why:?}");
        assert!(
            MfStep::try_from(MfConfig {
                surfaces: 1,
                ..MfConfig::default()
            })
            .is_err()
        );
        // A run goes on with another description of its codec and not with another codec.
        for edge in edges(&step, "h264") {
            let mut drive = Drive::of(&step, edge, described(&h264)).expect("opens");
            let why = drive.run.described(0, &vp9.to_map()).expect_err("refused");
            assert!(error::is_unsupported(&why));
        }
    });
}

#[test]
fn what_the_processor_decodes_is_not_called_the_drivers() {
    within(120, || {
        let step = MfStep::default();
        for codec in ["h264", "hevc"] {
            // Smaller than drivers take: Media Foundation decodes it on the processor whatever it was handed.
            let exact = Exact::new(codec, 64, 64);
            for edge in edges(&step, codec) {
                let out = decode(
                    &step,
                    edge,
                    &exact_packets(&exact),
                    units(&exact.packets(0, 6)),
                );
                if edge == SOFTWARE {
                    assert_eq!(out.expect("decodes").len(), 6);
                } else {
                    let why = out.expect_err("not the driver's");
                    println!("{codec} by {edge}: {}", why.message());
                    assert!(error::is_unsupported(&why), "{why:?}");
                }
            }
        }
    });
}

#[test]
fn low_latency_keeps_the_order() {
    within(120, || {
        let step = MfStep::try_from(MfConfig {
            low_latency: true,
            ..MfConfig::default()
        })
        .expect("a config");
        let mut make = Make::new("h264", 640, 368, 30);
        make.both_sides = 2;
        let stream = made(make).expect("made");
        for edge in edges(&step, "h264") {
            let out = decode(&step, edge, &stream.description(), stream.units()).expect("decodes");
            close(&out, &stream, edge);
        }
    });
}
