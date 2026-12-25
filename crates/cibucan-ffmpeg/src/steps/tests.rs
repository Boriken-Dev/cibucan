use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use std::sync::Mutex;

use cibucan::guatiao::Map;
use cibucan::guatiao::library::ProviderError;
use cibucan::model::{Described, Limit, Open, compare};
use cibucan::run::{Chain, Drain, Ended, Feed, Gone, Options, Waker};
use cibucan::unit::{Slots, Unit, unit_of_vec};
use cibucan::{BYTES, Source, into_run};
use cibucan_media::forms::{PICTURE, PacketDescription, PictureDescription};

use super::parts::{Part, Split};
use super::sample::{self, Sample};
use super::{Library, Pipeline};

fn library() -> &'static Library {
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
    let waker = Waker::new();
    let wake = {
        let waker = waker.clone();
        Arc::new(move || waker.wake())
    };
    let pipeline =
        Pipeline::open(library(), open, wake).map_err(|why| why.message().to_string())?;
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
    while (0..split.outputs()).any(|output| !split.ended(output)) || split.outputs() == 0 {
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
}

#[test]
fn a_made_sample_splits_back_into_its_two_tracks() {
    for container in ["video/mp2t", "video/mp4", "video/x-matroska"] {
        let made = sample::make(library(), &Sample::new(container, 320, 240)).expect("a sample");
        let found = tracks(&made);
        assert_eq!(found.len(), 2, "{container}: {found:?}");
        assert_eq!(found[0].0.codec, "h264");
        assert_eq!(found[0].0.width, Some(320));
        assert!(found[0].1 >= 48, "{container}: {} pictures", found[0].1);
        assert_eq!(found[1].0.codec, "aac");
        assert!(found[1].1 > 0);
    }
}

#[test]
fn a_whole_chain_scales_and_encodes_and_keeps_the_sound_as_it_is() {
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
}

#[test]
fn a_copy_hands_packets_on_without_decoding() {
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
}

#[test]
fn decoded_pictures_are_described_and_counted() {
    let made = sample::make(library(), &Sample::new("video/mp4", 320, 240)).expect("a sample");
    let kept = through(&open(&["split", "decode"], Vec::new()), &made).expect("decoded");
    assert_eq!(kept.units, 50);
}

#[test]
fn an_edge_this_build_has_not_is_refused() {
    let refused = Pipeline::open(
        library(),
        &open(&["encode.no_such_encoder"], Vec::new()),
        Arc::new(|| {}),
    );
    assert!(refused.is_err());
}

/// One decode handed to three encodes through a tee: every picture shared, none copied.
#[test]
fn one_decode_feeds_three_encodes_through_shares() {
    let made = sample::make(library(), &Sample::new("video/mp4", 320, 240)).expect("a sample");
    let encode = format!("encode.{}", h264_encoder());
    let mut chain = Chain::new(Options::default());
    let fed = chain.feed(Box::new(Bytes::of(&made)));
    let waker = Waker::new();
    let wake = {
        let waker = waker.clone();
        Arc::new(move || waker.wake())
    };
    let decode =
        Pipeline::open(library(), &open(&["split", "decode"], Vec::new()), wake).expect("a decode");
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
}

/// A device that proved itself decodes on its surfaces, and an encoder that takes them encodes from them.
#[test]
fn a_proven_device_decodes_onto_its_surfaces() {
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
}

#[test]
fn units_of_the_libraries_share_without_a_copy() {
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
}
