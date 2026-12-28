//! The edge `cues`: subtitle tracks read into screens, against what was made. Tracks are made by FFmpeg's own
//! encoders, and Blu-ray ones, which it does not write, from their layout.

#![cfg(feature = "library")]

extern crate alloc;

#[path = "support/cued_worker.rs"]
mod cued_worker;
#[path = "support/pgs.rs"]
mod pgs;
mod support;

use core::time::Duration;
use std::io::Read as _;
use std::time::Instant;

use cibucan::guatiao::{FromValue, Map, Value};
use cibucan::model::{Described, Open};
use cibucan::run::Waker;
use cibucan::unit::{Slots, Unit, flags, unit_of_vec};
use cibucan::{BYTES, RunHandle, Step};
use cibucan_ffmpeg::steps::sample::{self, Cue, CueTrack, Drawn, Sample};
use cibucan_ffmpeg::{FfmpegConfig, FfmpegStep};
use cibucan_media::cues::{CueCanvas, CueDescription, CueScreen, content};
use cibucan_media::forms::{CUES, PACKETS};
use cibucan_media::{PacketDescription, TimeBase};

fn step() -> FfmpegStep {
    FfmpegStep::try_from(FfmpegConfig {
        mode: Some("library".to_string()),
        worker: Some(env!("CARGO_BIN_EXE_cibucan-ffmpeg-worker").to_string()),
        ..FfmpegConfig::default()
    })
    .expect("a mode this build has")
}

/// A screen as it was given.
struct Given {
    at: i64,
    length: u64,
    flags: u32,
    screen: CueScreen,
}

/// What a run gave.
struct Run {
    said: Option<CueDescription>,
    screens: Vec<Given>,
}

/// Runs `open` over `units`, to its end.
fn drive(step: &FfmpegStep, open: Open, units: Vec<Unit>) -> Result<Run, String> {
    let waker = Waker::new();
    let run = step
        .open(open, waker.signal())
        .map_err(|why| why.message().to_string())?;
    let mut run = RunHandle::new(run);
    let mut made = Run {
        said: None,
        screens: Vec::new(),
    };
    let mut slots = Slots::new(4);
    let mut out = Slots::new(16);
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut take = |run: &mut RunHandle, made: &mut Run| -> Result<bool, String> {
        let moved = run
            .pull(0, &mut out)
            .map_err(|why| why.message().to_string())?;
        if moved.changed {
            let said = run.describe(0).map_err(|why| why.message().to_string())?;
            made.said = CueDescription::of(&said);
        }
        while let Some(unit) = out.take() {
            made.screens.push(Given {
                at: unit.start(),
                length: unit.length(),
                flags: unit.flags(),
                screen: CueScreen::of(&unit).ok_or("a unit that is no screen")?,
            });
        }
        assert!(Instant::now() < deadline, "it never ended");
        Ok(moved.ended)
    };
    for unit in units {
        assert!(slots.put(unit).is_ok());
        while !slots.is_empty() {
            run.offer(0, &mut slots)
                .map_err(|why| why.message().to_string())?;
            take(&mut run, &mut made)?;
        }
    }
    run.end(0).map_err(|why| why.message().to_string())?;
    while !take(&mut run, &mut made)? {
        std::thread::yield_now();
    }
    Ok(made)
}

/// `cues` over packets of the track `description` says.
fn read(description: &PacketDescription, packets: Vec<Unit>) -> Run {
    let open = Open {
        edges: vec!["cues".to_string()],
        inputs: vec![Described {
            form: PACKETS.to_string(),
            description: description.to_map(),
        }],
        ..Open::default()
    };
    drive(&step(), open, packets).expect("read")
}

/// `split` of a container into `cues`, giving its subtitle track `track`.
fn split(container: &[u8], track: u64) -> Result<Run, String> {
    let mut options = Map::new();
    options.set("text_track", track);
    let open = Open {
        edges: vec!["split".to_string(), "cues".to_string()],
        inputs: vec![Described::new(BYTES)],
        options,
        ..Open::default()
    };
    let units = container
        .chunks(64 * 1024)
        .map(|chunk| unit_of_vec(chunk.to_vec()))
        .collect();
    drive(&step(), open, units)
}

#[test]
fn a_track_that_is_no_number_or_has_no_split_is_refused() {
    let refused = |edges: &[&str], form: &str, track: Value| {
        let mut options = Map::new();
        options.set("text_track", track);
        let open = Open {
            edges: edges.iter().map(ToString::to_string).collect(),
            inputs: vec![Described::new(form)],
            options,
            ..Open::default()
        };
        drive(&step(), open, Vec::new()).err().expect("refused")
    };
    for track in [
        Value::from("first"),
        Value::from(-1i64),
        Value::from(u64::from(u32::MAX) + 1),
    ] {
        let why = refused(&["split", "cues"], BYTES, track);
        assert!(why.contains("`text_track` is a number"), "{why}");
    }
    let why = refused(&["cues"], PACKETS, Value::from(0u64));
    assert!(why.contains("begins with `split`"), "{why}");
}

fn packet(bytes: &[u8], at: i64, length: u64) -> Unit {
    let mut unit = unit_of_vec(bytes.to_vec());
    unit.set_place(at, length);
    unit.set_order(at);
    unit
}

fn track(codec: &str, canvas: (u32, u32), cues: &[Cue]) -> CueTrack {
    sample::cue_track(codec, canvas, cues).expect("made")
}

fn words(at_ms: i64, for_ms: u32, text: &str) -> Cue {
    Cue {
        at_ms,
        for_ms,
        text: text.to_string(),
        ..Cue::default()
    }
}

/// A line as its runs: the characters, and whether in italics.
type Line = Vec<(String, bool)>;

fn lines(screen: &CueScreen) -> Vec<Line> {
    screen
        .lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| (span.text.clone(), span.italic))
                .collect()
        })
        .collect()
}

fn upright(text: &str) -> Line {
    vec![(text.to_string(), false)]
}

/// Each screen's place, length and words, a line break written `/`.
fn said(run: &Run) -> Vec<(i64, u64, String)> {
    run.screens
        .iter()
        .map(|given| {
            (
                given.at,
                given.length,
                given.screen.text().replace('\n', "/"),
            )
        })
        .collect()
}

fn owned(screens: &[(i64, u64, &str)]) -> Vec<(i64, u64, String)> {
    screens
        .iter()
        .map(|&(at, length, text)| (at, length, text.to_string()))
        .collect()
}

const TEXT: [&str; 5] = ["subrip", "ass", "ssa", "mov_text", "webvtt"];

/// The codecs the edge takes: what this build reads.
fn codecs() -> Vec<String> {
    let edges = step().edges().expect("edges").edges;
    let cues = edges.iter().find(|edge| edge.name == "cues").expect("cues");
    let limit = cues.takes[0]
        .accepts
        .iter()
        .find(|limit| limit.property == "codec")
        .expect("codecs");
    <&[Value]>::try_from(&limit.value)
        .expect("a list")
        .iter()
        .map(|codec| String::from_value(codec).expect("a name"))
        .collect()
}

/// The codecs of text read here: FFmpeg 8 has no decoder named `ssa`, and calls such a track `ass`.
fn text_codecs() -> Vec<&'static str> {
    let read = codecs();
    TEXT.into_iter()
        .filter(|codec| read.iter().any(|name| name == codec))
        .collect()
}

#[test]
fn text_comes_as_plain_lines_with_italics_kept() {
    cibucan::testing::within(600, || {
        for codec in text_codecs() {
            let made = track(
                codec,
                (0, 0),
                &[
                    words(1000, 1500, "Plain & simple\\N{\\i1}slanted{\\i0} after"),
                    words(4000, 1000, "{\\b1}bold{\\b0}"),
                ],
            );
            let run = read(&made.description, made.packets);
            assert_eq!(
                said(&run),
                owned(&[
                    (1000, 1500, "Plain & simple/slanted after"),
                    (2500, 0, ""),
                    (4000, 1000, "bold"),
                    (5000, 0, ""),
                ]),
                "{codec}"
            );
            assert_eq!(
                lines(&run.screens[0].screen),
                vec![
                    upright("Plain & simple"),
                    vec![("slanted".to_string(), true), (" after".to_string(), false)],
                ],
                "{codec}"
            );
            assert_eq!(
                lines(&run.screens[2].screen),
                vec![upright("bold")],
                "{codec}"
            );
            assert!(run.screens.iter().all(|given| given.screen.canvas.is_none()
                && given.screen.pictures.is_empty()
                && given.flags & flags::BEGINS != 0
                && given.flags & flags::GAP == 0));
            let described = run.said.expect("described");
            assert_eq!(described.codec, codec);
            assert_eq!(described.content, content::TEXT);
            assert_eq!(described.time_base, TimeBase::of(1, 1000));
        }
    });
}

#[test]
fn braces_and_angles_of_the_words_stay_as_characters() {
    cibucan::testing::within(600, || {
        let made = track(
            "ass",
            (0, 0),
            &[words(0, 1000, "a \\{brace\\} <angle> &amp;")],
        );
        let run = read(&made.description, made.packets);
        assert_eq!(run.screens[0].screen.text(), "a {brace} <angle> &amp;");
    });
}

#[test]
fn lines_that_overlap_and_a_long_cue_come_as_screens() {
    cibucan::testing::within(600, || {
        let cues = [words(0, 600_000, "long"), words(1000, 1000, "short")];
        for codec in ["ass", "subrip"] {
            let made = track(codec, (0, 0), &cues);
            assert_eq!(
                said(&read(&made.description, made.packets)),
                owned(&[
                    (0, 600_000, "long"),
                    (1000, 1000, "long/short"),
                    (2000, 598_000, "long"),
                    (600_000, 0, ""),
                ]),
                "{codec}"
            );
        }
    });
}

#[test]
fn the_middle_of_a_track_and_a_time_that_goes_back() {
    cibucan::testing::within(600, || {
        let made = track(
            "subrip",
            (0, 0),
            &[words(1000, 500, "one"), words(9000, 500, "nine")],
        );
        let mut packets = made.packets.into_iter();
        let (one, nine) = (packets.next().expect("one"), packets.next().expect("nine"));
        let again = |unit: &Unit| packet(unit.bytes(0).unwrap(), unit.start(), unit.length());
        let run = read(&made.description, vec![again(&nine)]);
        assert_eq!(said(&run), owned(&[(9000, 500, "nine"), (9500, 0, "")]));
        let run = read(&made.description, vec![nine, one]);
        assert_eq!(
            said(&run),
            owned(&[(9000, 500, "nine"), (1000, 500, "one"), (1500, 0, "")])
        );
    });
}

/// A box with a white border two pixels thick around black.
fn boxed(x: u32, y: u32, width: u32, height: u32, forced: bool) -> Drawn {
    let indices = (0..height)
        .flat_map(|row| {
            (0..width).map(move |column| {
                let border = row < 2 || column < 2 || row >= height - 2 || column >= width - 2;
                if border { 1 } else { 2 }
            })
        })
        .collect();
    Drawn {
        x,
        y,
        width,
        height,
        colours: vec![[0, 0, 0, 0], [255, 255, 255, 255], [0, 0, 0, 255]],
        indices,
        forced,
    }
}

/// Asserts that the picture `png` at its place shows what `drawn` did, each channel within `near`.
#[track_caller]
fn shows(picture: &cibucan_media::cues::CuePicture, drawn: &Drawn, near: u8) {
    assert_eq!(
        (picture.x, picture.y, picture.width, picture.height),
        (drawn.x, drawn.y, drawn.width, drawn.height)
    );
    assert_eq!(picture.forced, drawn.forced);
    let decoded =
        image::load_from_memory_with_format(picture.png.as_ref(), image::ImageFormat::Png)
            .expect("a PNG")
            .into_rgba8();
    assert_eq!(decoded.dimensions(), (drawn.width, drawn.height));
    for (pixel, index) in decoded.pixels().zip(&drawn.indices) {
        let want = drawn.colours[usize::from(*index)];
        if want[3] == 0 {
            assert_eq!(pixel.0[3], 0);
        } else {
            for (got, want) in pixel.0.iter().zip(want) {
                assert!(got.abs_diff(want) <= near, "{:?} for {want}", pixel.0);
            }
        }
    }
}

#[test]
fn a_disc_picture_comes_with_its_place_and_length() {
    cibucan::testing::within(600, || {
        let drawn = boxed(100, 400, 64, 32, false);
        let made = track(
            "dvd_subtitle",
            (720, 576),
            &[Cue {
                at_ms: 1000,
                for_ms: 2000,
                drawn: vec![drawn.clone()],
                ..Cue::default()
            }],
        );
        let bytes = made.packets[0].bytes(0).unwrap().to_vec();
        let run = read(&made.description, made.packets);
        let shown = &run.screens[0];
        // The disc counts its end in steps of 1024/90 ms.
        assert_eq!(shown.at, 1000);
        assert!((1980..=2000).contains(&shown.length), "{}", shown.length);
        assert_eq!(
            shown.screen.canvas,
            Some(CueCanvas {
                width: 720,
                height: 576
            })
        );
        assert_eq!(shown.screen.pictures.len(), 1);
        shows(&shown.screen.pictures[0], &drawn, 0);
        assert_eq!(run.screens.len(), 2);
        assert!(run.screens[1].screen.is_clear());
        assert_eq!(run.screens[1].at, 1000 + shown.length as i64);
        assert_eq!(run.said.expect("described").content, content::PICTURES);

        // Sent in two parts, as a program stream does: one screen, from the first.
        let half = bytes.len() / 2;
        let run = read(
            &made.description,
            vec![
                packet(&bytes[..half], 1000, 0),
                packet(&bytes[half..], 1040, 0),
            ],
        );
        assert_eq!(run.screens[0].at, 1000);
        assert_eq!(run.screens[0].screen.pictures.len(), 1);
        shows(&run.screens[0].screen.pictures[0], &drawn, 0);

        // A first part whose rest never came: the next whole event is read by itself.
        let run = read(
            &made.description,
            vec![packet(&bytes[..half], 1000, 0), packet(&bytes, 3000, 2000)],
        );
        assert_eq!(run.screens[0].at, 3000);
        assert!(run.screens[0].flags & flags::GAP != 0);
        shows(&run.screens[0].screen.pictures[0], &drawn, 0);
    });
}

#[test]
fn a_broadcast_page_comes_with_its_time_out_and_an_empty_one_clears() {
    cibucan::testing::within(600, || {
        let drawn = boxed(200, 600, 64, 32, false);
        let made = track(
            "dvb_subtitle",
            (1280, 720),
            &[
                Cue {
                    at_ms: 1000,
                    for_ms: 5000,
                    drawn: vec![drawn.clone()],
                    ..Cue::default()
                },
                Cue {
                    at_ms: 3000,
                    ..Cue::default()
                },
            ],
        );
        let run = read(&made.description, made.packets);
        assert_eq!(run.screens.len(), 2);
        let shown = &run.screens[0];
        assert_eq!((shown.at, shown.length), (1000, 0));
        assert_eq!(
            shown.screen.canvas,
            Some(CueCanvas {
                width: 1280,
                height: 720
            })
        );
        assert_eq!(shown.screen.pictures.len(), 1);
        shows(&shown.screen.pictures[0], &drawn, 3);
        assert!(shown.screen.time_out.is_some_and(|after| after > 0));
        assert_eq!(run.screens[1].at, 3000);
        assert!(run.screens[1].screen.is_clear());
        assert_eq!(run.screens[1].screen.time_out, None);
    });
}

const HD: (u16, u16) = (1920, 1080);
const GREYS: [pgs::Entry; 3] = [(1, 235, 255), (2, 16, 255), (3, 126, 128)];

/// A Blu-ray object: a border of white around black, a half-clear grey in the middle row.
fn object(id: u16, x: u16, y: u16, width: u16, height: u16, forced: bool) -> pgs::Object {
    let drawn = boxed(0, 0, width.into(), height.into(), forced);
    let mut indices = drawn.indices;
    let middle = usize::from(height / 2) * usize::from(width);
    indices[middle + 2..middle + usize::from(width) - 2].fill(3);
    pgs::Object {
        id,
        x,
        y,
        width,
        height,
        indices,
        forced,
    }
}

fn drawn_of(object: &pgs::Object) -> Drawn {
    Drawn {
        x: object.x.into(),
        y: object.y.into(),
        width: object.width.into(),
        height: object.height.into(),
        colours: vec![
            [0, 0, 0, 0],
            [255, 255, 255, 255],
            [0, 0, 0, 255],
            [128, 128, 128, 128],
        ],
        indices: object.indices.clone(),
        forced: object.forced,
    }
}

fn blu_ray() -> PacketDescription {
    PacketDescription {
        codec: "hdmv_pgs_subtitle".to_string(),
        medium: "text".to_string(),
        time_base: TimeBase::of(1, 1000),
        ..PacketDescription::default()
    }
}

#[test]
fn blu_ray_pictures_come_two_at_once_and_an_empty_one_clears() {
    cibucan::testing::within(600, || {
        let pair = [
            object(1, 100, 900, 400, 20, false),
            object(2, 1000, 50, 24, 12, true),
        ];
        let single = [object(3, 0, 0, 1920, 8, false)];
        let shown = pgs::display_set(HD, 0, pgs::State::Epoch, &GREYS, &pair);
        let cleared = pgs::display_set(HD, 1, pgs::State::Normal, &GREYS, &[]);
        let after = pgs::display_set(HD, 2, pgs::State::Epoch, &GREYS, &single);
        let run = read(
            &blu_ray(),
            vec![
                packet(&shown, 1000, 0),
                packet(&cleared, 3000, 0),
                packet(&after, 5000, 0),
            ],
        );
        let places: Vec<(i64, u64, usize)> = run
            .screens
            .iter()
            .map(|given| (given.at, given.length, given.screen.pictures.len()))
            .collect();
        assert_eq!(places, vec![(1000, 0, 2), (3000, 0, 0), (5000, 0, 1)]);
        let canvas = Some(CueCanvas {
            width: 1920,
            height: 1080,
        });
        assert!(
            run.screens
                .iter()
                .all(|given| given.screen.canvas == canvas)
        );
        for (picture, object) in run.screens[0].screen.pictures.iter().zip(&pair) {
            shows(picture, &drawn_of(object), 2);
        }
        shows(&run.screens[2].screen.pictures[0], &drawn_of(&single[0]), 2);

        // Joined in the middle: what only says where to show things never sent gives nothing, and no half picture.
        let unsent = pgs::display_set(HD, 9, pgs::State::Normal, &GREYS, &pair);
        let run = read(
            &blu_ray(),
            vec![
                packet(&unsent, 500, 0),
                packet(&cleared, 800, 0),
                packet(&shown, 1000, 0),
            ],
        );
        let places: Vec<(i64, usize)> = run
            .screens
            .iter()
            .map(|given| (given.at, given.screen.pictures.len()))
            .collect();
        assert_eq!(places, vec![(800, 0), (1000, 2)]);
        assert!(run.screens[0].flags & flags::GAP != 0);
        assert!(run.screens[1].flags & flags::GAP == 0);
    });
}

#[test]
fn a_picture_past_its_canvas_is_passed_over() {
    cibucan::testing::within(600, || {
        let outside = [object(1, 1900, 1070, 64, 32, false)];
        let inside = [object(2, 10, 10, 64, 32, false)];
        let run = read(
            &blu_ray(),
            vec![
                packet(
                    &pgs::display_set(HD, 0, pgs::State::Epoch, &GREYS, &outside),
                    0,
                    0,
                ),
                packet(
                    &pgs::display_set(HD, 1, pgs::State::Epoch, &GREYS, &inside),
                    100,
                    0,
                ),
            ],
        );
        assert_eq!(run.screens.len(), 1);
        assert_eq!(
            (run.screens[0].at, run.screens[0].screen.pictures.len()),
            (100, 1)
        );
        assert!(run.screens[0].flags & flags::GAP != 0);
    });
}

/// Nothing out of bounds, whatever was read.
#[track_caller]
fn sound(given: &Given) {
    let screen = &given.screen;
    assert!(screen.lines.len() <= 64);
    for span in screen.lines.iter().flat_map(|line| &line.spans) {
        assert!(!span.text.is_empty() && !span.text.chars().any(char::is_control));
    }
    for picture in &screen.pictures {
        let canvas = screen.canvas.expect("a canvas");
        assert!(canvas.width <= 8192 && canvas.height <= 8192);
        assert!(picture.x + picture.width <= canvas.width);
        assert!(picture.y + picture.height <= canvas.height);
        let decoded =
            image::load_from_memory_with_format(picture.png.as_ref(), image::ImageFormat::Png)
                .expect("a PNG");
        assert_eq!(
            (decoded.width(), decoded.height()),
            (picture.width, picture.height)
        );
    }
}

/// `packet` cut at each of its bytes, then with bits turned, by a fixed seed.
fn damaged(packet: &[u8]) -> Vec<Vec<u8>> {
    let mut made: Vec<Vec<u8>> = (0..packet.len())
        .map(|end| packet[..end].to_vec())
        .collect();
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = move |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % below as u64) as usize
    };
    for _ in 0..1500 {
        let mut turned = packet.to_vec();
        for _ in 0..=next(8) {
            let at = next(turned.len());
            turned[at] ^= 1 << next(8);
        }
        made.push(turned);
    }
    made
}

/// Feeds every damaged form of `good` to one run, then `good` itself after a gap: it must still be read.
fn survives(description: &PacketDescription, good: &[u8], length: u64) {
    let codec = description.codec.clone();
    let mut packets: Vec<Unit> = damaged(good)
        .iter()
        .enumerate()
        .map(|(at, bytes)| packet(bytes, at as i64 * 10, length))
        .collect();
    let last = packets.len() as i64 * 10 + 100_000_000;
    let mut whole = packet(good, last, length);
    whole.set_flags(whole.flags() | flags::GAP);
    packets.push(whole);
    let run = read(description, packets);
    run.screens.iter().for_each(sound);
    assert!(
        run.screens
            .iter()
            .any(|given| given.at >= last && !given.screen.is_clear()),
        "{codec}: the whole packet was not read after the damaged ones"
    );
}

#[test]
fn damaged_packets_are_passed_over_in_bounds() {
    cibucan::testing::within(900, || {
        let shown = pgs::display_set(
            HD,
            0,
            pgs::State::Epoch,
            &GREYS,
            &[object(1, 100, 900, 64, 20, false)],
        );
        survives(&blu_ray(), &shown, 0);
        for codec in ["dvd_subtitle", "dvb_subtitle"] {
            let made = track(
                codec,
                (720, 576),
                &[Cue {
                    at_ms: 0,
                    for_ms: 1000,
                    drawn: vec![boxed(100, 400, 64, 32, false)],
                    ..Cue::default()
                }],
            );
            survives(&made.description, made.packets[0].bytes(0).unwrap(), 1000);
        }
        for codec in text_codecs() {
            let made = track(
                codec,
                (0, 0),
                &[words(0, 1000, "{\\i1}some{\\i0} words\\Nmore")],
            );
            survives(&made.description, made.packets[0].bytes(0).unwrap(), 1000);
        }
    });
}

#[test]
fn what_is_no_subtitle_track_is_refused_in_words() {
    cibucan::testing::within(600, || {
        let sound = PacketDescription {
            codec: "aac".to_string(),
            medium: "sound".to_string(),
            time_base: TimeBase::of(1, 48_000),
            ..PacketDescription::default()
        };
        let open = Open {
            edges: vec!["cues".to_string()],
            inputs: vec![Described {
                form: PACKETS.to_string(),
                description: sound.to_map(),
            }],
            ..Open::default()
        };
        let refused = drive(&step(), open, Vec::new()).err().expect("refused");
        assert!(refused.contains("text_track"), "{refused}");
    });
}

#[test]
fn the_edge_takes_the_codecs_the_build_reads_and_gives_screens() {
    cibucan::testing::within(600, || {
        let edges = step().edges().expect("edges").edges;
        let cues = edges.iter().find(|edge| edge.name == "cues").expect("cues");
        assert_eq!(cues.gives[0].form, CUES);
        let read = codecs();
        for codec in [
            "subrip",
            "ass",
            "mov_text",
            "webvtt",
            "hdmv_pgs_subtitle",
            "dvd_subtitle",
            "dvb_subtitle",
        ] {
            assert!(read.iter().any(|name| name == codec), "{codec} of {read:?}");
        }
        assert_eq!(
            cibucan_ffmpeg::steps::forms_of(&["cues".to_string()]),
            (PACKETS, CUES)
        );
    });
}

/// A film of ten seconds with sound and subtitle tracks, in `container`.
fn film(container: &str, tracks: Vec<CueTrack>) -> Vec<u8> {
    let step = step();
    let film = Sample {
        pictures: 250,
        ..Sample::new(container, 320, 180)
    };
    sample::make_with(step.library(), &film, tracks).expect("a film")
}

fn spoken(codec: &str, language: &str, cues: &[(i64, &str)]) -> CueTrack {
    let cues: Vec<Cue> = cues
        .iter()
        .map(|&(at, text)| words(at, 1000, text))
        .collect();
    let mut made = track(codec, (0, 0), &cues);
    made.description.language = Some(language.to_string());
    made
}

/// The screens with words, their places in milliseconds.
fn heard(run: &Run) -> Vec<(i64, String)> {
    let base = run.said.as_ref().expect("described").time_base;
    run.screens
        .iter()
        .filter(|given| !given.screen.is_clear())
        .map(|given| (base.millis(given.at).expect("a time"), given.screen.text()))
        .collect()
}

/// The words of `heard` against the pictures of `film`, whose last was made to end at ten seconds. A container may count
/// from the sound's first sample or from the first picture to be decoded, both before zero, which moves every track
/// alike; an MP4 written as it is made still puts the first picture itself at zero, so the last one is measured.
#[track_caller]
fn near(film: &[u8], heard: &[(i64, String)], made: &[(i64, &str)]) {
    let tracks = sample::probe(film).expect("the film reads back");
    let picture = tracks.iter().find(|track| track.medium == "picture");
    let moved = (picture.expect("a picture").end * 1000.0).round() as i64 - 10_000;
    assert_eq!(heard.len(), made.len(), "{heard:?}");
    for ((at, text), (made_at, made_text)) in heard.iter().zip(made) {
        assert!(
            (at - moved).abs_diff(*made_at) <= 20,
            "the pictures moved by {moved}, {heard:?}"
        );
        assert_eq!(text, made_text, "{heard:?}");
    }
}

#[test]
fn split_gives_one_subtitle_track_of_a_film_to_cues() {
    cibucan::testing::within(600, || {
        let english = [(1000, "one"), (5000, "five"), (9000, "nine")];
        let spanish = [(2000, "dos"), (6000, "seis")];
        let disc = {
            let shown = pgs::display_set(
                HD,
                0,
                pgs::State::Epoch,
                &GREYS,
                &[object(1, 100, 900, 64, 20, false)],
            );
            let cleared = pgs::display_set(HD, 1, pgs::State::Normal, &GREYS, &[]);
            CueTrack {
                description: blu_ray(),
                packets: vec![packet(&shown, 3000, 0), packet(&cleared, 4000, 0)],
            }
        };
        let film_bytes = film(
            "video/x-matroska",
            vec![
                spoken("ass", "eng", &english),
                spoken("subrip", "spa", &spanish),
                disc,
            ],
        );

        let run = split(&film_bytes, 0).expect("english");
        near(&film_bytes, &heard(&run), &english);
        let described = run.said.expect("described");
        assert_eq!(
            (described.codec.as_str(), described.language.as_deref()),
            ("ass", Some("eng"))
        );
        assert_eq!((described.forced, described.title), (None, None));

        let run = split(&film_bytes, 1).expect("spanish");
        near(&film_bytes, &heard(&run), &spanish);
        assert_eq!(
            run.said.expect("described").language.as_deref(),
            Some("spa")
        );

        let run = split(&film_bytes, 2).expect("disc");
        let base = run.said.as_ref().expect("described").time_base;
        let places: Vec<(i64, usize)> = run
            .screens
            .iter()
            .map(|given| (base.millis(given.at).unwrap(), given.screen.pictures.len()))
            .collect();
        assert_eq!(places.len(), 2, "{places:?}");
        assert!(
            places[0].0.abs_diff(3000) <= 50 && places[0].1 == 1,
            "{places:?}"
        );
        assert!(
            places[1].0.abs_diff(4000) <= 50 && places[1].1 == 0,
            "{places:?}"
        );

        let missing = split(&film_bytes, 3).err().expect("no such track");
        assert!(missing.contains("no text track 3"), "{missing}");

        // Begun at a time: the file sliced there.
        let mut slice =
            cibucan_kit::slice::open(std::io::Cursor::new(&film_bytes), 6000).expect("sliced");
        // The slice says where its first picture is, which the sound's lead puts some milliseconds late.
        assert!(slice.begins_at_ms() <= 6050, "{}", slice.begins_at_ms());
        let mut from = Vec::new();
        slice.read_to_end(&mut from).expect("read");
        let later = heard(&split(&from, 0).expect("from a time"));
        assert!(later.iter().any(|(_, text)| text == "nine"), "{later:?}");
        assert!(later.iter().all(|(_, text)| text != "one"), "{later:?}");

        let mp4 = film("video/mp4", vec![spoken("mov_text", "eng", &english)]);
        near(&mp4, &heard(&split(&mp4, 0).expect("an MP4")), &english);

        // A stretch alone: what is said in it, and nothing long after it.
        for film_bytes in [&film_bytes, &mp4] {
            let mut slice =
                cibucan_kit::slice::between(std::io::Cursor::new(film_bytes), 4000, 5500)
                    .expect("sliced");
            let mut stretch = Vec::new();
            slice.read_to_end(&mut stretch).expect("read");
            let heard = heard(&split(&stretch, 0).expect("a stretch"));
            assert!(heard.iter().any(|(_, text)| text == "five"), "{heard:?}");
            assert!(heard.iter().all(|(_, text)| text != "nine"), "{heard:?}");
        }
        let ts = film(
            "video/mp2t",
            vec![{
                let mut made = track(
                    "dvb_subtitle",
                    (720, 576),
                    &[Cue {
                        at_ms: 2000,
                        for_ms: 1000,
                        drawn: vec![boxed(100, 400, 64, 32, false)],
                        ..Cue::default()
                    }],
                );
                made.description.language = Some("eng".to_string());
                made
            }],
        );
        let run = split(&ts, 0).expect("a transport stream");
        assert_eq!(
            run.screens
                .iter()
                .map(|given| given.screen.pictures.len())
                .collect::<Vec<_>>(),
            vec![1]
        );
    });
}

/// Subtitles as a disc draws them: rows of strokes with soft edges and an outline, 1,200 by 120.
fn lettering() -> pgs::Object {
    let (width, height) = (1200u16, 120u16);
    let indices = (0..u32::from(height))
        .flat_map(|y| {
            (0..u32::from(width)).map(move |x| {
                // A cell a letter: two upright strokes and a bar, at places that differ by the letter.
                let letter = x / 40;
                let (cx, cy) = (x % 40, y % 60);
                let bar = 20 + (letter * 7) % 20;
                let inside = |from: u32, to: u32, at: u32| {
                    if at >= from && at < to {
                        3
                    } else if at + 1 >= from && at < to + 1 {
                        2
                    } else if at + 3 >= from && at < to + 3 {
                        1
                    } else {
                        0
                    }
                };
                let upright = inside(8, 14, cx).max(inside(24 + letter % 4, 30 + letter % 4, cx));
                let upright = upright.min(inside(12, 48, cy));
                let across = inside(bar, bar + 6, cy).min(inside(8, 30, cx));
                match upright.max(across) {
                    3 => 1,
                    2 => 3,
                    1 => 2,
                    _ => 0,
                }
            })
        })
        .collect();
    pgs::Object {
        id: 1,
        x: 360,
        y: 900,
        width,
        height,
        indices,
        forced: false,
    }
}

/// What is measured rather than proved: `cargo test --release --test subtitles -- --ignored --nocapture`.
#[test]
#[ignore = "prints measures"]
fn measures() {
    cibucan::testing::within(900, || {
        let drawn = lettering();
        let raw = drawn.indices.len() + 4 * 4;
        let sets: Vec<Unit> = (0..500)
            .map(|at| {
                let shown = pgs::display_set(
                    HD,
                    at,
                    pgs::State::Epoch,
                    &GREYS,
                    core::slice::from_ref(&drawn),
                );
                packet(&shown, i64::from(at) * 2000, 0)
            })
            .collect();
        let coded = sets[0].bytes(0).unwrap().len();
        let began = Instant::now();
        let run = read(&blu_ray(), sets);
        let took = began.elapsed();
        let png = run.screens[0].screen.pictures[0].png.as_ref().len();
        eprintln!(
            "a 1200x120 picture of lettering: {png} bytes as PNG, {raw} as indices and palette, {coded} as coded; \
             500 of them read in {took:?}"
        );

        let cues: Vec<Cue> = (0..20_000)
            .map(|at| {
                words(
                    at * 2000,
                    1500,
                    "A line of ordinary length\\Nand {\\i1}another{\\i0}",
                )
            })
            .collect();
        let made = track("subrip", (0, 0), &cues);
        let began = Instant::now();
        let run = read(&made.description, made.packets);
        eprintln!(
            "20000 cues of text: {} screens in {:?}",
            run.screens.len(),
            began.elapsed()
        );

        let step = step();
        let busy = Sample {
            pictures: 1500,
            busy: true,
            bit_rate: Some(20_000_000),
            ..Sample::new("video/x-matroska", 1280, 720)
        };
        let lines: Vec<(i64, &str)> = (0..30).map(|at| (at * 2000, "a line")).collect();
        let bytes = sample::make_with(step.library(), &busy, vec![spoken("subrip", "eng", &lines)])
            .expect("a film");
        let began = Instant::now();
        let run = split(&bytes, 0).expect("read");
        eprintln!(
            "the text track of a Matroska film of {} bytes: {} screens in {:?}",
            bytes.len(),
            run.screens.len(),
            began.elapsed()
        );
    });
}
