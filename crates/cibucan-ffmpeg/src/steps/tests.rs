use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use std::sync::Mutex;

use cibucan::guatiao::library::ProviderError;
use cibucan::guatiao::{Map, Value};
use cibucan::model::{Described, Limit, Open, compare};
use cibucan::run::{Chain, Drain, Ended, Feed, Gone, Options, Waker};
use cibucan::unit::{Slots, Unit, unit_of_vec};
use cibucan::{BYTES, Source, into_run};
use cibucan_media::forms::{
    PICTURE, PacketDescription, PictureDescription, colour, framing, property, request,
};

use super::colour::Colour;
use super::parts::{Asked, Decode, Encode, Part, Split};
use super::sample::{self, Sample};
use super::{Library, Pipeline};
use crate::arguments::Keyframes;
use crate::raw;

pub(super) fn library() -> &'static Library {
    static LIBRARY: std::sync::OnceLock<Library> = std::sync::OnceLock::new();
    LIBRARY.get_or_init(Library::default)
}

/// Bytes in units of 64 KiB, fed as they are asked for.
struct Bytes(Vec<Unit>);

impl Bytes {
    fn of(bytes: &[u8]) -> Bytes {
        Bytes(
            bytes
                .chunks(64 * 1024)
                .rev()
                .map(|chunk| unit_of_vec(chunk.to_vec()))
                .collect(),
        )
    }
}

impl Feed for Bytes {
    fn feed(&mut self, out: &mut Slots, _waker: &Waker) -> Result<bool, ProviderError> {
        while let Some(unit) = self.0.pop() {
            if let Err(unit) = out.put(unit) {
                self.0.push(unit);
                break;
            }
        }
        Ok(!self.0.is_empty())
    }
}

/// Units fed as they are, from a list.
struct Units(Vec<Unit>);

impl Feed for Units {
    fn feed(&mut self, out: &mut Slots, _waker: &Waker) -> Result<bool, ProviderError> {
        while let Some(unit) = self.0.pop() {
            if let Err(unit) = out.put(unit) {
                self.0.push(unit);
                break;
            }
        }
        Ok(!self.0.is_empty())
    }
}

/// What a drain was given: the bytes, and how many units.
#[derive(Default)]
struct Kept {
    bytes: Vec<u8>,
    units: usize,
    on_device: usize,
}

struct Keep(Arc<Mutex<Kept>>);

impl Drain for Keep {
    fn take(&mut self, _output: u32, unit: Unit) -> Result<(), Gone> {
        let mut kept = self.0.lock().unwrap();
        kept.units += 1;
        if unit.buffer() == cibucan::unit::buffer::SURFACE {
            kept.on_device += 1;
        } else if let Some(bytes) = unit.bytes(0)
            && unit.parts().len() == 1
        {
            kept.bytes.extend_from_slice(bytes);
        }
        Ok(())
    }
}

fn open(edges: &[&str], holds: Vec<Limit>) -> Open {
    Open {
        edges: edges.iter().map(ToString::to_string).collect(),
        inputs: alloc::vec![Described::new(BYTES)],
        holds: alloc::vec![holds],
        ..Open::default()
    }
}

/// Runs `open` over `input` in this process, through the core's runner.
fn through(open: &Open, input: &[u8]) -> Result<Kept, String> {
    through_changed(open, input, |_| {})
}

/// As [`through`], with `change` made to the pipeline before it runs.
fn through_changed(
    open: &Open,
    input: &[u8],
    change: impl FnOnce(&mut Pipeline),
) -> Result<Kept, String> {
    let waker = Waker::new();
    let wake = {
        let waker = waker.clone();
        Arc::new(move || waker.wake())
    };
    let mut pipeline =
        Pipeline::open(library(), open, wake).map_err(|why| why.message().to_string())?;
    change(&mut pipeline);
    let mut chain = Chain::new(Options::default());
    let fed = chain.feed(Box::new(Bytes::of(input)));
    let stage = chain.stage(
        into_run(pipeline),
        alloc::vec![Source {
            stage: None,
            at: fed
        }],
        waker,
    );
    let kept = Arc::new(Mutex::new(Kept::default()));
    chain.drain(
        Source {
            stage: Some(stage),
            at: 0,
        },
        Box::new(Keep(Arc::clone(&kept))),
        0,
    );
    match chain
        .start()
        .map_err(|why| why.message().to_string())?
        .wait()
    {
        Ended::Finished => {}
        Ended::Failed { error, .. } => return Err(error.message().to_string()),
        other => return Err(format!("{other:?}")),
    }
    Ok(core::mem::take(&mut *kept.lock().unwrap()))
}

/// What a container holds: each track's description and how many packets.
fn tracks(bytes: &[u8]) -> Vec<(PacketDescription, usize)> {
    let mut split = Split::start(Arc::new(|| {})).expect("a split");
    split.described(0, &Map::new()).expect("described");
    let mut counts: Vec<usize> = Vec::new();
    let take = |split: &mut Split, counts: &mut Vec<usize>| {
        for output in 0..split.outputs() {
            while let Some(_packet) = split.take(output).expect("packets") {
                if counts.len() <= output as usize {
                    counts.resize(output as usize + 1, 0);
                }
                counts[output as usize] += 1;
            }
        }
    };
    for chunk in Bytes::of(bytes).0.into_iter().rev() {
        let mut unit = Some(chunk);
        while let Some(held) = unit.take() {
            unit = split.put(0, held).expect("taken");
            take(&mut split, &mut counts);
            if unit.is_some() {
                std::thread::yield_now();
            }
        }
    }
    split.end(0).expect("ended");
    while split.reading() {
        split.check().expect("a container that can be read");
        take(&mut split, &mut counts);
        std::thread::yield_now();
    }
    take(&mut split, &mut counts);
    (0..split.outputs())
        .map(|output| {
            let described = split
                .describe(output)
                .and_then(|map| PacketDescription::of(&map))
                .expect("a described track");
            (described, counts.get(output as usize).copied().unwrap_or(0))
        })
        .collect()
}

fn h264_encoder() -> String {
    library()
        .found()
        .expect("found")
        .encoders
        .iter()
        .filter(|proven| proven.picture && proven.codec == "h264")
        .min_by_key(|proven| proven.hardware)
        .map(|proven| proven.name.clone())
        .expect("an encoder of H.264 here")
}

#[test]
fn what_this_build_has_is_found_by_running_it() {
    cibucan::testing::within(600, || {
        let found = library().found().expect("the libraries are here");
        eprintln!("decodes {:?}", found.decodes);
        eprintln!("writes {:?}", found.writes);
        for proven in &found.encoders {
            eprintln!(
                "encoder {} ({}{}) surfaces {:?}",
                proven.name,
                proven.codec,
                if proven.hardware { ", on a device" } else { "" },
                proven.surfaces
            );
        }
        for device in &found.devices {
            eprintln!(
                "device {} on {} decodes {:?}",
                device.kind, device.surface, device.decodes
            );
        }
        for failed in &found.failed {
            eprintln!("failed: {failed}");
        }
        assert!(found.decodes.iter().any(|codec| codec == "h264"));
        assert!(found.writes.iter().any(|essence| essence == "video/mp4"));
        assert!(found.encoders.iter().any(|proven| proven.codec == "h264"));
        let edges = library().edges().expect("edges").edges;
        assert!(edges.iter().any(|edge| edge.name == "split"));
        assert!(
            edges
                .iter()
                .all(|edge| edge.joins.as_deref() == Some(super::JOINS))
        );
    });
}

#[test]
fn a_made_sample_splits_back_into_its_two_tracks() {
    cibucan::testing::within(600, || {
        for container in ["video/mp2t", "video/mp4", "video/x-matroska"] {
            let made =
                sample::make(library(), &Sample::new(container, 320, 240)).expect("a sample");
            let found = tracks(&made);
            assert_eq!(found.len(), 2, "{container}: {found:?}");
            assert_eq!(found[0].0.codec, "h264");
            assert_eq!(found[0].0.width, Some(320));
            // MP4 and Matroska carry `avcC` and lengths of 4 bytes; a transport stream, start codes, or says nothing.
            let framing = (found[0].0.framing.as_deref(), found[0].0.length_size);
            if container == "video/mp2t" {
                assert!(
                    matches!(framing, (None | Some(framing::ANNEX_B), None)),
                    "{framing:?}"
                );
            } else {
                assert_eq!(framing, (Some(framing::LENGTH), Some(4)), "{container}");
            }
            assert_eq!(found[1].0.framing, None, "not a codec framed so");
            assert!(found[0].1 >= 48, "{container}: {} pictures", found[0].1);
            assert_eq!(found[1].0.codec, "aac");
            assert!(found[1].1 > 0);
        }
    });
}

#[test]
fn a_whole_chain_scales_and_encodes_and_keeps_the_sound_as_it_is() {
    cibucan::testing::within(600, || {
        let made = sample::make(library(), &Sample::new("video/mp2t", 640, 360)).expect("a sample");
        let encode = format!("encode.{}", h264_encoder());
        let edges = [
            "split",
            "decode",
            "filter.picture",
            encode.as_str(),
            "join2.video/mp4",
        ];
        let holds = alloc::vec![
            Limit::new("width", compare::AT_MOST, 320_u64),
            Limit::new("bit_rate", compare::AT_MOST, 400_000_u64),
        ];
        let kept = through(&open(&edges, holds), &made).expect("converted");
        let found = tracks(&kept.bytes);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].0.width, Some(320));
        assert_eq!(found[0].0.height, Some(180));
        assert!(found[0].1 >= 48, "{} pictures", found[0].1);
        assert_eq!(found[1].0.codec, "aac");
    });
}

#[test]
fn a_copy_hands_packets_on_without_decoding() {
    cibucan::testing::within(600, || {
        let made = sample::make(library(), &Sample::new("video/mp2t", 320, 240)).expect("a sample");
        let kept = through(
            &open(&["split", "join2.video/x-matroska"], Vec::new()),
            &made,
        )
        .expect("copied");
        let found = tracks(&kept.bytes);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].0.codec, "h264");
        assert!(found[0].1 >= 48);
    });
}

#[test]
fn decoded_pictures_are_described_and_counted() {
    cibucan::testing::within(600, || {
        let made = sample::make(library(), &Sample::new("video/mp4", 320, 240)).expect("a sample");
        let kept = through(&open(&["split", "decode"], Vec::new()), &made).expect("decoded");
        assert_eq!(kept.units, 50);
    });
}

#[test]
fn an_edge_this_build_has_not_is_refused() {
    cibucan::testing::within(600, || {
        let refused = Pipeline::open(
            library(),
            &open(&["encode.no_such_encoder"], Vec::new()),
            Arc::new(|| {}),
        );
        assert!(refused.is_err());
    });
}

/// One decode handed to three encodes through a tee: every picture shared, none copied.
#[test]
fn one_decode_feeds_three_encodes_through_shares() {
    cibucan::testing::within(600, || {
        let made = sample::make(library(), &Sample::new("video/mp4", 320, 240)).expect("a sample");
        let encode = format!("encode.{}", h264_encoder());
        let mut chain = Chain::new(Options::default());
        let fed = chain.feed(Box::new(Bytes::of(&made)));
        let waker = Waker::new();
        let wake = {
            let waker = waker.clone();
            Arc::new(move || waker.wake())
        };
        let decode = Pipeline::open(library(), &open(&["split", "decode"], Vec::new()), wake)
            .expect("a decode");
        let decoded = chain.stage(
            into_run(decode),
            alloc::vec![Source {
                stage: None,
                at: fed
            }],
            waker,
        );
        let picture = PictureDescription {
            width: 320,
            height: 240,
            layout: cibucan_media::forms::layout::YUV420P.to_string(),
            frame_rate: Some(25_000),
            interlaced: Some(false),
            surface: None,
            time_base: Some(cibucan_media::forms::TimeBase::of(1, 25)),
            detail: None,
            ..PictureDescription::default()
        };
        let mut kept = Vec::new();
        for _ in 0..3 {
            let waker = Waker::new();
            let wake = {
                let waker = waker.clone();
                Arc::new(move || waker.wake())
            };
            let mut described = Described::new(PICTURE);
            described.description = picture.to_map();
            let encodes = Open {
                edges: alloc::vec![encode.clone(), "join.video/mp2t".to_string()],
                inputs: alloc::vec![described],
                ..Open::default()
            };
            let stage = chain.stage(
                into_run(Pipeline::open(library(), &encodes, wake).expect("an encode")),
                alloc::vec![Source {
                    stage: Some(decoded),
                    at: 0
                }],
                waker,
            );
            let into = Arc::new(Mutex::new(Kept::default()));
            chain.drain(
                Source {
                    stage: Some(stage),
                    at: 0,
                },
                Box::new(Keep(Arc::clone(&into))),
                0,
            );
            kept.push(into);
        }
        let ended = chain.start().expect("started").wait();
        assert!(matches!(ended, Ended::Finished), "{ended:?}");
        for into in kept {
            let found = tracks(&into.lock().unwrap().bytes);
            assert_eq!(found.len(), 1);
            assert!(found[0].1 >= 48, "{} pictures", found[0].1);
        }
    });
}

/// A device that proved itself decodes on its surfaces, and an encoder that takes them encodes from them.
#[test]
fn a_proven_device_decodes_onto_its_surfaces() {
    cibucan::testing::within(600, || {
        let found = library().found().expect("found");
        let Some(device) = found.devices.first() else {
            eprintln!("no device proved itself here: {:?}", found.failed);
            assert!(
                std::env::var("CIBUCAN_TEST_DEVICE").is_err(),
                "a device was asked for"
            );
            return;
        };
        let made = sample::make(library(), &Sample::new("video/mp4", 640, 360)).expect("a sample");
        let decode = format!("decode.{}", device.kind);
        let kept = through(&open(&["split", decode.as_str()], Vec::new()), &made).expect("decoded");
        assert_eq!(kept.units, 50);
        assert_eq!(kept.on_device, 50);
        let download = format!("download.{}", device.surface);
        let kept = through(
            &open(&["split", decode.as_str(), download.as_str()], Vec::new()),
            &made,
        )
        .expect("downloaded");
        assert_eq!((kept.units, kept.on_device), (50, 0));
        if let Some(encoder) = found
            .encoders
            .iter()
            .find(|proven| proven.surfaces.contains(&device.surface))
        {
            let encode = format!("encode.{}", encoder.name);
            let edges = ["split", decode.as_str(), encode.as_str(), "join2.video/mp4"];
            let kept = through(&open(&edges, Vec::new()), &made).expect("encoded from surfaces");
            let found = tracks(&kept.bytes);
            assert!(found[0].1 >= 48, "{} pictures", found[0].1);
        }
    });
}

#[test]
fn units_of_the_libraries_share_without_a_copy() {
    cibucan::testing::within(600, || {
        let mut units: Vec<Unit> = (0..4)
            .filter_map(|at| super::test_picture(64, 48, at))
            .collect();
        assert_eq!(units.len(), 4);
        for unit in &mut units {
            let first = unit.bytes(0).map(<[u8]>::as_ptr);
            let shared = unit.share().expect("a frame shares");
            assert_eq!(shared.bytes(0).map(<[u8]>::as_ptr), first);
            let writable = cibucan::unit::flags::WRITABLE;
            assert!(unit.flags() & writable == 0 && shared.flags() & writable == 0);
        }
        let feed = Units(units);
        drop(feed);
    });
}

/// The library's steps as one step of the core's kind, as the engine's own step opens them.
struct LibraryStep;

impl cibucan::Step for LibraryStep {
    fn edges(&self) -> Result<cibucan::Edges, ProviderError> {
        library().edges()
    }

    fn open(
        &self,
        open: Open,
        signal: cibucan::guatiao::library::Object<dyn cibucan::Signal>,
    ) -> Result<cibucan::guatiao::library::Object<dyn cibucan::Run>, ProviderError> {
        library().open(&open, Arc::new(move || signal.wake()))
    }
}

fn pictures(count: i64) -> Vec<Unit> {
    (0..count)
        .filter_map(|at| super::test_picture(64, 48, at))
        .collect()
}

fn picture_open(edge: &str, description: Map) -> Open {
    Open {
        edges: alloc::vec![edge.to_string()],
        inputs: alloc::vec![Described {
            form: PICTURE.to_string(),
            description,
        }],
        ..Open::default()
    }
}

#[test]
fn the_steps_pass_the_contract_suite() {
    cibucan::testing::within(600, || {
        let made = sample::make(library(), &Sample::new("video/mp4", 160, 120)).expect("a sample");
        let bytes = || {
            made.chunks(16 * 1024)
                .map(|chunk| unit_of_vec(chunk.to_vec()))
                .collect()
        };
        cibucan::testing::suite(
            &LibraryStep,
            &open(&["split", "decode"], Vec::new()),
            &bytes,
        )
        .expect("split and decode pass");
        let encode = picture_open("encode.mpeg2video", super::test_description(64, 48));
        cibucan::testing::suite(&LibraryStep, &encode, &|| pictures(12)).expect("encode passes");
    });
}

fn asked(b_frames: u32, global_header: bool) -> Asked {
    Asked {
        bit_rate: Some(300_000),
        global_header,
        keyframe_ms: 100_000,
        b_frames: Some(b_frames),
        colour: Colour::default(),
        keyframes: None,
        rate_from_times: false,
        preset: None,
        low_latency: false,
        to_quality: false,
        language: None,
        one_sound: false,
    }
}

/// Puts `units` into `part`, doing `before(part, at)` before each, then ends it and takes everything: what came out,
/// with every unit taken before the part said it ended, and nothing after.
fn put_all(
    part: &mut dyn Part,
    units: Vec<Unit>,
    before: &mut dyn FnMut(&mut dyn Part, usize),
) -> Vec<Unit> {
    let mut given = Vec::new();
    for (at, unit) in units.into_iter().enumerate() {
        before(part, at);
        let back = part.put(0, unit).expect("put");
        assert!(
            back.is_none(),
            "an encoder of this test takes every picture"
        );
        while let Some(made) = part.take(0).expect("taken") {
            given.push(made);
        }
    }
    part.end(0).expect("ended");
    let mut rounds = 0;
    while !part.ended(0) {
        match part.take(0).expect("taken") {
            Some(made) => given.push(made),
            None => {
                rounds += 1;
                assert!(rounds < 10_000, "it never ended");
                std::thread::yield_now();
            }
        }
    }
    assert!(
        part.take(0).expect("taken").is_none(),
        "nothing after its end"
    );
    given
}

fn key_frames(packets: &[Unit]) -> Vec<i64> {
    let mut keys: Vec<i64> = packets
        .iter()
        .filter(|packet| packet.flags() & cibucan::unit::flags::BEGINS != 0)
        .map(Unit::start)
        .collect();
    keys.sort_unstable();
    keys
}

#[test]
fn an_encoder_codes_a_picture_by_itself_when_asked() {
    cibucan::testing::within(600, || {
        let mut encode = Encode::new("mpeg2video", true, asked(0, false));
        encode
            .described(0, &super::test_description(64, 48))
            .expect("described");
        let packets = put_all(&mut encode, pictures(20), &mut |part, at| {
            if at == 10 {
                part.ask(0, request::KEY_FRAME, &Value::null())
                    .expect("a picture encoder knows it");
            }
        });
        assert_eq!(packets.len(), 20);
        assert_eq!(key_frames(&packets), [0, 10]);
        let unknown = encode
            .ask(0, "acme.unknown", &Value::null())
            .expect_err("unknown");
        assert!(cibucan::error::is_unsupported(&unknown));
    });
}

#[test]
fn reducing_the_rate_carries_source_keys_and_keeps_the_requested_piece_start() {
    let mut filter = super::parts::Filter::new(
        true,
        alloc::vec![Limit::at_most(
            super::parts::picture_property::FRAME_RATE,
            15_000_u64,
        )],
        Colour::default(),
    );
    let mut description = PictureDescription::of(&super::test_description(64, 48)).unwrap();
    description.frame_rate = Some(30_000);
    description.time_base = Some(cibucan_media::forms::TimeBase::of(1, 30));
    let source = (0..64)
        .map(|at| {
            let unit = super::test_picture(64, 48, at).unwrap();
            let mut frame =
                raw::picture_of(unit, ffmpeg_next::format::Pixel::YUV420P, 64, 48).unwrap();
            raw::set_key(&mut frame, at % 17 == 0);
            raw::picture_unit(&mut frame).unwrap()
        })
        .collect();
    let (kept, described) = super::run_part(&mut filter, &description.to_map(), source).unwrap();
    let count = kept.len();
    let mut encode = Encode::new(
        &h264_encoder(),
        true,
        Asked {
            keyframes: Some(Keyframes::Source),
            ..asked(0, false)
        },
    );
    encode.described(0, &described.unwrap()).unwrap();
    let packets = put_all(&mut encode, kept, &mut |part, at| {
        if at == 23 {
            part.ask(0, request::KEY_FRAME, &Value::null()).unwrap();
        }
    });
    assert_eq!(packets.len(), count);
    assert_eq!(key_frames(&packets), [0, 9, 17, 23, 26]);
}

#[test]
fn every_picture_marked_as_one_to_begin_at_forgets_what_came_before() {
    cibucan::testing::within(600, || {
        let name = h264_encoder();
        let mut encode = Encode::new(&name, true, asked(0, true));
        encode
            .described(0, &super::test_description(320, 180))
            .expect("described");
        let pictures = (0..60).filter_map(|at| super::test_picture(320, 180, at));
        let packets = put_all(&mut encode, pictures.collect(), &mut |part, at| {
            if at % 20 == 10 {
                part.ask(0, request::KEY_FRAME, &Value::null())
                    .expect("a picture encoder knows it");
            }
        });
        assert!(key_frames(&packets).len() >= 4, "{name}");
        for packet in &packets {
            let bytes = packet.bytes(0).expect("in memory");
            let idr = bytes
                .windows(4)
                .any(|at| at[..3] == [0, 0, 1] && at[3] & 0x1f == 5);
            let begins = packet.flags() & cibucan::unit::flags::BEGINS != 0;
            assert_eq!(idr, begins, "{name} at {}", packet.start());
        }
    });
}

#[test]
fn a_bit_rate_held_while_it_runs_opens_the_encoder_anew_and_tells_the_change() {
    cibucan::testing::within(600, || {
        let mut encode = Encode::new("mpeg2video", true, asked(0, false));
        encode
            .described(0, &super::test_description(64, 48))
            .expect("described");
        let mut first = None;
        let packets = put_all(&mut encode, pictures(20), &mut |part, at| {
            if at == 10 {
                first = part.describe(0);
                part.hold(0, &Limit::at_most(property::BIT_RATE, 2_000_000))
                    .expect("a bit rate changes while it runs");
            }
        });
        assert_eq!(packets.len(), 20);
        assert_eq!(
            encode.changes(0),
            1,
            "one change, told after the units before it"
        );
        assert_eq!(
            key_frames(&packets),
            [0, 10],
            "the encoder opened anew begins anew"
        );
        assert_ne!(
            first,
            encode.describe(0),
            "the description says the new rate"
        );
        let refused = encode
            .hold(0, &Limit::at_most("width", 32))
            .expect_err("not the size");
        assert!(cibucan::error::is_unsupported(&refused));

        let mut contained = Encode::new("mpeg2video", true, asked(0, true));
        let refused = contained
            .hold(0, &Limit::at_most(property::BIT_RATE, 2_000_000))
            .expect_err("a setup said once up front cannot change");
        assert!(cibucan::error::is_unsupported(&refused));
    });
}

#[test]
fn reordered_pictures_all_come_out_before_the_end_with_their_colour() {
    cibucan::testing::within(600, || {
        let mut picture =
            PictureDescription::of(&super::test_description(64, 48)).expect("pictures");
        picture.matrix = Some(colour::matrix::BT709.to_string());
        picture.range = Some(colour::range::LIMITED.to_string());
        picture.primaries = Some(colour::primaries::BT709.to_string());
        picture.transfer = Some(colour::transfer::BT709.to_string());
        let mut encode = Encode::new("mpeg2video", true, asked(2, false));
        encode.described(0, &picture.to_map()).expect("described");
        let packets = put_all(&mut encode, pictures(24), &mut |_, _| {});
        assert_eq!(packets.len(), 24);
        let starts: Vec<i64> = packets.iter().map(Unit::start).collect();
        assert!(
            starts.windows(2).any(|pair| pair[1] < pair[0]),
            "B pictures come after the pictures they are coded from: {starts:?}"
        );
        let described = encode.describe(0).expect("packets described");

        let mut decode = super::parts::Decode::new(None);
        decode.described(0, &described).expect("described");
        let decoded = put_all(&mut decode, packets, &mut |_, _| {});
        let starts: Vec<i64> = decoded.iter().map(Unit::start).collect();
        assert_eq!(
            starts,
            (0..24).collect::<Vec<_>>(),
            "in order, every one, before the end"
        );
        let back =
            PictureDescription::of(&decode.describe(0).expect("described")).expect("pictures");
        assert_eq!(
            (back.matrix, back.range, back.primaries, back.transfer),
            (
                picture.matrix,
                picture.range,
                picture.primaries,
                picture.transfer
            ),
            "what was stated is read back"
        );
    });
}

/// A filter to RGB converts by what the pictures state, and by the host's colour only when they state none.
#[test]
fn a_filter_to_rgb_uses_the_stated_colour_else_the_hosts() {
    cibucan::testing::within(600, || {
        let to_rgb = |stated: Option<&str>, hosts: &str| -> Vec<u8> {
            let mut picture =
                PictureDescription::of(&super::test_description(64, 48)).expect("pictures");
            picture.range = stated.map(ToString::to_string);
            let mut filter = super::parts::Filter::new(
                true,
                alloc::vec![Limit::new(
                    property::LAYOUT,
                    compare::EXACTLY,
                    cibucan_media::forms::layout::BGRA8
                )],
                Colour {
                    matrix: Some(colour::matrix::BT709.to_string()),
                    range: Some(hosts.to_string()),
                    ..Colour::default()
                },
            );
            filter.described(0, &picture.to_map()).expect("described");
            let made = put_all(&mut filter, pictures(1), &mut |_, _| {});
            let out =
                PictureDescription::of(&filter.describe(0).expect("described")).expect("pictures");
            assert_eq!(out.layout, cibucan_media::forms::layout::BGRA8);
            // Light of 60 at the 61st pixel of the first row: limited and full range read it apart.
            made[0].bytes(0).expect("in memory")[60 * 4..61 * 4].to_vec()
        };
        let limited = to_rgb(None, colour::range::LIMITED);
        let full = to_rgb(None, colour::range::FULL);
        assert_ne!(
            limited, full,
            "the host's range is used when none is stated"
        );
        assert_eq!(
            to_rgb(Some(colour::range::FULL), colour::range::LIMITED),
            full,
            "what is stated wins"
        );
        assert_eq!(
            to_rgb(Some(colour::range::LIMITED), colour::range::FULL),
            limited,
            "what is stated wins"
        );
    });
}

/// An H.264 encoder of the libraries says its packets come after start codes, and the colour it was given.
#[test]
fn an_h264_encoder_says_its_framing_and_colour() {
    cibucan::testing::within(600, || {
        let name = h264_encoder();
        let mut picture =
            PictureDescription::of(&super::test_description(320, 240)).expect("pictures");
        picture.matrix = Some(colour::matrix::BT709.to_string());
        let mut encode = Encode::new(&name, true, asked(0, false));
        encode.described(0, &picture.to_map()).expect("described");
        let units: Vec<Unit> = (0..4)
            .filter_map(|at| super::test_picture(320, 240, at))
            .collect();
        let _ = put_all(&mut encode, units, &mut |_, _| {});
        let packets =
            PacketDescription::of(&encode.describe(0).expect("described")).expect("packets");
        assert_eq!(packets.codec, "h264", "{name}");
        assert_eq!(packets.framing.as_deref(), Some(framing::ANNEX_B), "{name}");
        assert_eq!(packets.length_size, None);
        assert_eq!(packets.matrix.as_deref(), Some(colour::matrix::BT709));
        assert_eq!(packets.transfer, None, "not stated, not guessed");
    });
}

/// Takes what `part` gives until it gives nothing: what it gave, and whether it said it ended.
fn take_all(part: &mut dyn Part) -> (Vec<Unit>, bool) {
    let mut given = Vec::new();
    while let Some(unit) = part.take(0).expect("taken") {
        given.push(unit);
    }
    (given, part.ended(0))
}

/// Asked to give what they hold, an encoder of pictures with B pictures and a decoder of them give every unit their
/// input held so far without ending, and take more after.
#[test]
fn an_encoder_and_a_decoder_give_what_they_hold_when_asked_without_ending() {
    cibucan::testing::within(600, || {
        let give = cibucan::model::request::GIVE_HELD;
        let mut encode = Encode::new("mpeg2video", true, asked(2, false));
        encode
            .described(0, &super::test_description(64, 48))
            .expect("described");
        let mut packets = Vec::new();
        let mut units = pictures(24).into_iter();
        for unit in units.by_ref().take(12) {
            assert!(encode.put(0, unit).expect("put").is_none());
            packets.extend(take_all(&mut encode).0);
        }
        assert!(
            packets.len() < 12,
            "B pictures wait for the picture after them"
        );
        encode.ask(0, give, &Value::null()).expect("it knows it");
        let (given, ended) = take_all(&mut encode);
        packets.extend(given);
        assert!(!ended, "asked to give, not to end");
        assert_eq!(packets.len(), 12, "every picture put so far is coded");
        let packets = {
            let mut rest = put_all(&mut encode, units.collect(), &mut |_, _| {});
            packets.append(&mut rest);
            packets
        };
        assert_eq!(packets.len(), 24);
        assert_eq!(key_frames(&packets), [0, 12], "it begins anew after giving");
        assert_eq!(encode.changes(0), 1, "and says so in its place");

        let described = encode.describe(0).expect("packets described");
        let mut decode = super::parts::Decode::new(None);
        decode.described(0, &described).expect("described");
        let mut pictures = Vec::new();
        let mut packets = packets.into_iter();
        for unit in packets.by_ref().take(12) {
            assert!(decode.put(0, unit).expect("put").is_none());
            pictures.extend(take_all(&mut decode).0);
        }
        assert!(
            pictures.len() < 12,
            "a decoder holds pictures for those after them"
        );
        decode.ask(0, give, &Value::null()).expect("it knows it");
        let mut ended = false;
        for _ in 0..1000 {
            let (given, over) = take_all(&mut decode);
            pictures.extend(given);
            ended |= over;
            if pictures.len() >= 12 {
                break;
            }
            std::thread::yield_now();
        }
        assert!(!ended, "asked to give, not to end");
        let starts: Vec<i64> = pictures.iter().map(Unit::start).collect();
        assert_eq!(
            starts,
            (0..12).collect::<Vec<_>>(),
            "every picture of the packets put"
        );
        let rest = put_all(&mut decode, packets.collect(), &mut |_, _| {});
        let starts: Vec<i64> = rest.iter().map(Unit::start).collect();
        assert_eq!(
            starts,
            (12..24).collect::<Vec<_>>(),
            "and the rest after, from its key"
        );
        let unknown = decode
            .ask(0, "acme.unknown", &Value::null())
            .expect_err("unknown");
        assert!(cibucan::error::is_unsupported(&unknown));
    });
}

/// A run driven on this thread over `units`: what came out of output 0, and its description.
fn drive(
    run: cibucan::guatiao::library::Object<dyn cibucan::Run>,
    units: Vec<Unit>,
) -> (Vec<Unit>, Option<Map>) {
    let mut run = cibucan::RunHandle::new(run);
    let mut given = Vec::new();
    let mut slots = Slots::new(4);
    let mut out = Slots::new(4);
    let mut take = |run: &mut cibucan::RunHandle, given: &mut Vec<Unit>| {
        let moved = run.pull(0, &mut out).expect("pulled");
        while let Some(unit) = out.take() {
            given.push(unit);
        }
        moved
    };
    for unit in units {
        let _ = slots.put(unit);
        while !slots.is_empty() {
            run.offer(0, &mut slots).expect("offered");
            take(&mut run, &mut given);
        }
    }
    run.end(0).expect("ended");
    let deadline = std::time::Instant::now() + core::time::Duration::from_secs(60);
    while !take(&mut run, &mut given).ended {
        assert!(std::time::Instant::now() < deadline, "it never ended");
        std::thread::yield_now();
    }
    let description = run.describe(0).ok();
    (given, description)
}

/// A D3D11 device is protected for other threads, and its pictures say their device, who may read them, how many may
/// be held and the part shown of a padded texture; they are given back from another thread.
#[test]
fn d3d11_pictures_say_what_a_receiver_needs() {
    cibucan::testing::within(600, || {
        let device = match raw::Device::open("d3d11va", None) {
            Ok(device) => device,
            Err(why) => {
                eprintln!("no D3D11 here: {why}");
                assert!(
                    std::env::var("CIBUCAN_TEST_DEVICE").is_err(),
                    "a device was asked for"
                );
                return;
            }
        };
        assert_eq!(device.protected(), Some(true));
        let luid = device.named().expect("a D3D11 device has an adapter");
        assert!(luid.starts_with("luid:") && luid.len() == 21, "{luid}");
        let found = library().found().expect("found");
        if !found.devices.iter().any(|found| found.kind == "d3d11va") {
            eprintln!("D3D11 did not prove itself here: {:?}", found.failed);
            return;
        }
        // 360 lines, not whole blocks of 16: a texture of more lines says the part shown.
        let made = sample::make(library(), &Sample::new("video/mp4", 640, 360)).expect("a sample");
        let run = library()
            .open(
                &open(&["split", "decode.d3d11va"], Vec::new()),
                Arc::new(|| {}),
            )
            .expect("opens");
        let (pictures, description) = drive(run, Bytes::of(&made).0.into_iter().rev().collect());
        assert_eq!(pictures.len(), 50);
        let picture = PictureDescription::of(&description.expect("described")).expect("pictures");
        assert_eq!(picture.surface.as_deref(), Some("d3d11"));
        assert_eq!(picture.device.as_deref(), Some(luid.as_str()));
        assert_eq!(picture.held, Some(super::parts::SPARE));
        let readers = picture.readers.expect("who may read it");
        assert!(
            readers
                .iter()
                .any(|reader| reader == cibucan_media::surface::reader::VIDEO_PROCESSOR),
            "{readers:?}"
        );
        if picture.height > 360 {
            assert_eq!(
                picture.visible,
                Some(cibucan_media::forms::Visible {
                    left: 0,
                    top: 0,
                    width: 640,
                    height: 360
                })
            );
        }
        std::thread::spawn(move || drop(pictures))
            .join()
            .expect("given back from another thread");
    });
}

/// The decoder of a live conversion has few frame threads, so it gives its first picture after few packets; that of a
/// whole one has as many as FFmpeg takes by itself. A sound decoder has one either way.
#[test]
fn only_a_live_conversions_decoder_holds_few_pictures_back() {
    cibucan::testing::within(600, || {
        let made = sample::make(
            library(),
            &Sample {
                b_frames: Some(2),
                ..Sample::new("video/mp4", 320, 180)
            },
        )
        .expect("a sample");
        let conversion = |words: &[&str]| {
            let words = words.iter().map(ToString::to_string);
            crate::library::Conversion::from_words(words).expect("words")
        };
        let decoded = |track: usize, words: &[&str]| {
            let conversion = conversion(words);
            let crate::library::Picture::Encoded(encoding) = &conversion.picture else {
                panic!("a picture that is encoded");
            };
            let (described, packets) = tracks_of(&made).swap_remove(track);
            let mut decode = match track {
                0 => super::conversion::picture_decoder(None, &[], encoding),
                _ => Decode::new(None),
            };
            decode.described(0, &described).expect("described");
            for (before, unit) in packets.into_iter().enumerate() {
                assert!(decode.put(0, unit).expect("put").is_none());
                if decode.take(0).expect("taken").is_some() {
                    return (before + 1, decode.threads().expect("open"));
                }
            }
            panic!("nothing was decoded");
        };
        let live: &[&str] = &["to=mp4", "picture=h264"];
        let whole: &[&str] = &["to=mp4", "picture=h264", "ahead=yes"];
        let cores = std::thread::available_parallelism().map_or(2, |cores| cores.get());
        let (live_packets, live_threads) = decoded(0, live);
        let (whole_packets, whole_threads) = decoded(0, whole);
        assert_eq!(live_threads, cores.min(2));
        let by_itself = {
            let mut decode = Decode::new(None);
            let (described, packets) = tracks_of(&made).swap_remove(0);
            decode.described(0, &described).expect("described");
            let first = packets.into_iter().next().expect("a packet");
            assert!(decode.put(0, first).expect("put").is_none());
            decode.threads().expect("open")
        };
        assert_eq!(whole_threads, by_itself);
        // A machine of one or two cores holds no more back for a whole input than for a live one.
        if cores > 2 {
            assert!(whole_threads > live_threads, "{whole_threads}");
            assert!(
                live_packets < whole_packets,
                "{live_packets} packets live, {whole_packets} whole"
            );
        }
        assert_eq!(decoded(1, live).1, 1);
        // Its split waits for fewer pictures, and so does one that hands them on: nothing says those are all there.
        assert!(super::conversion::reading(&conversion(live)).live);
        assert!(!super::conversion::reading(&conversion(whole)).live);
        assert!(super::conversion::reading(&conversion(&["to=mp4", "picture=copy"])).live);
    });
}

/// What a container holds: each track's description and its packets.
fn tracks_of(bytes: &[u8]) -> Vec<(Map, Vec<Unit>)> {
    let mut split = Split::start(Arc::new(|| {})).expect("a split");
    split.described(0, &Map::new()).expect("described");
    let mut packets: Vec<Vec<Unit>> = Vec::new();
    let take = |split: &mut Split, packets: &mut Vec<Vec<Unit>>| {
        for output in 0..split.outputs() {
            while let Some(packet) = split.take(output).expect("packets") {
                if packets.len() <= output as usize {
                    packets.resize_with(output as usize + 1, Vec::new);
                }
                packets[output as usize].push(packet);
            }
        }
    };
    for chunk in Bytes::of(bytes).0.into_iter().rev() {
        let mut unit = Some(chunk);
        while let Some(held) = unit.take() {
            unit = split.put(0, held).expect("taken");
            take(&mut split, &mut packets);
            if unit.is_some() {
                std::thread::yield_now();
            }
        }
    }
    split.end(0).expect("ended");
    while split.reading() {
        split.check().expect("a container that can be read");
        take(&mut split, &mut packets);
        std::thread::yield_now();
    }
    take(&mut split, &mut packets);
    packets.resize_with(split.outputs() as usize, Vec::new);
    packets
        .into_iter()
        .enumerate()
        .map(|(output, units)| {
            (
                split.describe(output as u32).expect("a described track"),
                units,
            )
        })
        .collect()
}

/// Each description said, with the count of units given before it.
type Said = Vec<(usize, Map)>;

/// A run driven on this thread over `units`: what came out of output 0, and each description it said with the
/// count of units given before it.
fn drive_said(
    run: cibucan::guatiao::library::Object<dyn cibucan::Run>,
    units: Vec<Unit>,
) -> Result<(Vec<Unit>, Said), String> {
    let mut run = cibucan::RunHandle::new(run);
    let mut given = Vec::new();
    let mut said = Vec::new();
    let mut slots = Slots::new(4);
    let mut out = Slots::new(4);
    let fail = |why: ProviderError| why.message().to_string();
    let mut take = |run: &mut cibucan::RunHandle,
                    given: &mut Vec<Unit>,
                    said: &mut Vec<(usize, Map)>|
     -> Result<bool, String> {
        let moved = run.pull(0, &mut out).map_err(fail)?;
        if moved.changed {
            said.push((given.len(), run.describe(0).map_err(fail)?));
        }
        while let Some(unit) = out.take() {
            given.push(unit);
        }
        Ok(moved.ended)
    };
    for unit in units {
        let _ = slots.put(unit);
        while !slots.is_empty() {
            run.offer(0, &mut slots).map_err(fail)?;
            take(&mut run, &mut given, &mut said)?;
        }
    }
    run.end(0).map_err(fail)?;
    let deadline = std::time::Instant::now() + core::time::Duration::from_secs(120);
    while !take(&mut run, &mut given, &mut said)? {
        if std::time::Instant::now() > deadline {
            return Err("it never ended".to_string());
        }
        std::thread::yield_now();
    }
    Ok((given, said))
}

/// Puts `units` in `part` and takes what it gives to its end: each unit, and each description with the count of
/// units taken before it, as a run tells them.
fn put_said(part: &mut dyn Part, units: Vec<Unit>) -> Result<(Vec<Unit>, Said), String> {
    let fail = |why: ProviderError| why.message().to_string();
    let mut given = Vec::new();
    let mut said: Vec<(usize, Map)> = Vec::new();
    let mut seen = u64::MAX;
    let mut take = |part: &mut dyn Part,
                    given: &mut Vec<Unit>,
                    said: &mut Vec<(usize, Map)>|
     -> Result<(), String> {
        loop {
            let changes = part.changes(0);
            let Some(unit) = part.take(0).map_err(fail)? else {
                return Ok(());
            };
            if changes != seen {
                seen = changes;
                said.push((given.len(), part.describe(0).ok_or("not described")?));
            }
            given.push(unit);
        }
    };
    for unit in units {
        let mut unit = Some(unit);
        let mut tries = 0;
        while let Some(held) = unit.take() {
            unit = part.put(0, held).map_err(fail)?;
            take(part, &mut given, &mut said)?;
            tries += 1;
            if tries > 10_000 {
                return Err("it stopped taking".to_string());
            }
        }
    }
    part.end(0).map_err(fail)?;
    let mut rounds = 0;
    while !part.ended(0) {
        take(part, &mut given, &mut said)?;
        rounds += 1;
        if rounds > 100_000 {
            return Err("it never ended".to_string());
        }
        std::thread::yield_now();
    }
    Ok((given, said))
}

/// Pictures `from..until` of `width` by `height`, encoded by `encoder` with its setup in the stream.
fn coded(encoder: &str, width: u32, height: u32, from: i64, until: i64) -> (Map, Vec<Unit>) {
    let mut encode = Encode::new(
        encoder,
        true,
        Asked {
            keyframe_ms: 2000,
            ..Asked::default()
        },
    );
    let pictures = (from..until)
        .filter_map(|at| super::test_picture(width, height, at))
        .collect();
    let (packets, described) = super::run_part(
        &mut encode,
        &super::test_description(width, height),
        pictures,
    )
    .expect("encoded");
    (described.expect("described"), packets)
}

/// Packets of one track joined into a container of type `essence`.
fn joined(essence: &str, described: &Map, packets: Vec<Unit>) -> Result<Vec<u8>, String> {
    let fail = |why: ProviderError| why.message().to_string();
    let mut join = super::parts::Join::new(essence, 1, Arc::new(|| {})).map_err(fail)?;
    join.described(0, described).map_err(fail)?;
    let mut bytes = Vec::new();
    for packet in packets {
        let mut packet = Some(packet);
        while let Some(held) = packet.take() {
            packet = join.put(0, held).map_err(fail)?;
            while let Some(chunk) = join.take(0).map_err(fail)? {
                bytes.extend_from_slice(chunk.bytes(0).unwrap_or(&[]));
            }
        }
    }
    join.end(0).map_err(fail)?;
    while let Some(chunk) = join.take(0).map_err(fail)? {
        bytes.extend_from_slice(chunk.bytes(0).unwrap_or(&[]));
    }
    Ok(bytes)
}

/// A transport stream of 50 pictures of 320 by 240, then 50 of 160 by 120, by `encoder`: one track whose size
/// changes in the stream.
fn two_sizes(encoder: &str) -> Vec<u8> {
    let (described, mut packets) = coded(encoder, 320, 240, 0, 50);
    packets.extend(coded(encoder, 160, 120, 50, 100).1);
    joined("video/mp2t", &described, packets).expect("joined")
}

/// The size a description says.
fn size_of(description: &Map) -> (u32, u32) {
    let picture = PictureDescription::of(description).expect("pictures");
    (picture.width, picture.height)
}

/// Opens `edges` of a run over a container's bytes.
fn run_of(
    edges: &[&str],
    holds: Vec<Limit>,
) -> cibucan::guatiao::library::Object<dyn cibucan::Run> {
    library()
        .open(&open(edges, holds), Arc::new(|| {}))
        .expect("opens")
}

mod apart;
mod aspect;
mod at_change;
mod at_most;
mod blank;
mod changes;
mod clock;
mod d3d11_lock;
mod damage;
mod encoder_ends;
mod fallback;
mod full_range;
mod join;
mod jumps;
mod more;
mod names;
mod opening;
mod rotation;
mod sound;
mod split;
mod still;
mod surfaces;

#[test]
fn a_rule_says_which_pictures_are_coded_by_themselves_counted_or_on_the_clock() {
    cibucan::testing::within(600, || {
        let by = |keyframes: Keyframes, from: i64| {
            let mut encode = Encode::new(
                "mpeg2video",
                true,
                Asked {
                    keyframes: Some(keyframes),
                    ..asked(0, false)
                },
            );
            encode
                .described(0, &super::test_description(64, 48))
                .expect("described");
            let units = (from..from + 150)
                .filter_map(|at| super::test_picture(64, 48, at))
                .collect();
            key_frames(&put_all(&mut encode, units, &mut |_, _| {}))
        };
        // Six seconds at 25 a second: every two seconds from the first picture.
        assert_eq!(by(Keyframes::Counted, 0), [0, 50, 100]);
        // From 1.32 s on the item's clock: the first, then the first of each two seconds of the clock.
        assert_eq!(
            by(Keyframes::Clock { began_ms: 1_320 }, 33),
            [33, 50, 100, 150]
        );
    });
}

#[test]
fn an_encoder_reads_the_rate_from_the_first_pictures_times_when_the_one_stated_is_not_it() {
    cibucan::testing::within(600, || {
        let rate_of = |rate_from_times: bool| {
            let mut encode = Encode::new(
                "mpeg2video",
                true,
                Asked {
                    rate_from_times,
                    ..asked(0, false)
                },
            );
            // A clock's ticks stated as the rate: 90,000 a second, for pictures 40 ms apart.
            let mut described =
                PictureDescription::of(&super::test_description(64, 48)).expect("pictures");
            described.frame_rate = Some(90_000_000);
            encode.described(0, &described.to_map()).expect("described");
            let packets = put_all(&mut encode, pictures(10), &mut |_, _| {});
            assert_eq!(packets.len(), 10);
            encode
                .describe(0)
                .and_then(|map| PacketDescription::of(&map))
                .and_then(|packets| packets.frame_rate)
        };
        assert_eq!(rate_of(true), Some(25_000));
        assert_eq!(rate_of(false), Some(90_000_000));
    });
}

#[test]
fn the_systems_encoders_and_decoders_are_tried_first_and_ffmpegs_after_quietly() {
    cibucan::testing::within(600, || {
        // AMF's needs AMD's driver, which this build names whether or not the machine has it; one that is not in
        // the build is passed over.
        let mut encode = Encode::trying(
            &["h264_nosuch", "h264_amf", "mpeg2video"],
            true,
            asked(0, false),
        );
        let (packets, described) =
            super::run_part(&mut encode, &super::test_description(64, 48), pictures(10))
                .expect("encoded");
        let described = described
            .and_then(|map| PacketDescription::of(&map))
            .expect("described");
        if described.codec == "h264" {
            eprintln!("this machine's AMF encoder opened: nothing was left to try");
            return;
        }
        assert_eq!(described.codec, "mpeg2video");
        let mut decode = Decode::trying_system(&["mpeg2_qsv", "mpeg2_cuvid", "mpeg2_mediacodec"]);
        let (pictures, _) =
            super::run_part(&mut decode, &described.to_map(), packets).expect("decoded");
        assert_eq!(pictures.len(), 10);
    });
}

#[test]
fn an_encoder_asked_for_no_bit_rate_is_given_one_for_its_pictures_or_codes_to_a_quality() {
    cibucan::testing::within(600, || {
        let rate_of = |name: &str, bit_rate: Option<u64>, to_quality: bool| {
            let asked = Asked {
                bit_rate,
                to_quality,
                ..asked(0, false)
            };
            let mut encode = Encode::new(name, true, asked);
            let units = (0..12)
                .filter_map(|at| super::test_picture(320, 240, at))
                .collect();
            let (packets, described) =
                super::run_part(&mut encode, &super::test_description(320, 240), units)
                    .expect("encoded");
            assert_eq!(packets.len(), 12, "{name}");
            described
                .and_then(|map| PacketDescription::of(&map))
                .and_then(|packets| packets.bit_rate)
        };
        // Not asked for a quality: a rate for the size. Asked for one, MPEG-2 is held to its quantizer.
        let given = u64::from(super::rules::bitrate_for("mpeg2video", 320, 240, 25.0)) * 1000;
        assert_eq!(rate_of("mpeg2video", None, false), Some(given));
        assert_eq!(rate_of("mpeg2video", None, true), None);
        assert_eq!(rate_of("mpeg2video", Some(500_000), true), Some(500_000));
        let found = library().found().expect("found");
        for name in ["libx264", "libsvtav1"] {
            if found.encoders.iter().any(|proven| proven.name == name) {
                assert_eq!(rate_of(name, None, true), None, "{name}");
                assert_eq!(rate_of(name, Some(400_000), true), Some(400_000), "{name}");
            }
        }
    });
}

#[test]
fn a_picture_a_little_late_or_given_twice_is_left_out() {
    cibucan::testing::within(600, || {
        let mut encode = Encode::new("mpeg2video", true, asked(0, false));
        // One twice, one late by two pictures.
        let units = [100, 101, 101, 99, 102]
            .into_iter()
            .filter_map(|at| super::test_picture(64, 48, at))
            .collect();
        let (packets, _) =
            super::run_part(&mut encode, &super::test_description(64, 48), units).expect("encoded");
        let starts: Vec<i64> = packets.iter().map(Unit::start).collect();
        assert_eq!(starts, [100, 101, 102]);
    });
}
