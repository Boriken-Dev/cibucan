//! Real inputs, made here with the build's own encoders, run whole from split to join in this process and in the
//! worker: an interlaced MPEG-2 broadcast with AC-3 5.1, a Matroska film with B pictures, two AC-3 tracks and
//! subtitles, HEVC of 10 bits, a variable rate, sound alone, a file cut off in the middle and a stream joined in
//! the middle. For each: the duration, the picture count, sound and picture in step at the start and the end
//! (within one picture), and what is not carried said in words.

#![cfg(feature = "library")]

extern crate alloc;

use alloc::sync::Arc;
use std::sync::Mutex;

use cibucan::guatiao::library::ProviderError;
use cibucan::model::{Described, Limit, Open};
use cibucan::run::{Chain, Drain, Ended, Feed, Gone, Options, Waker};
use cibucan::unit::{Slots, Unit, unit_of_vec};
use cibucan::{BYTES, Source, Step};
use cibucan_ffmpeg::steps::sample::{self, Probed, Sample};
use cibucan_ffmpeg::{FfmpegConfig, FfmpegStep};

struct Bytes(Vec<Unit>);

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

struct Keep(Arc<Mutex<Vec<u8>>>);

impl Drain for Keep {
    fn take(&mut self, _output: u32, unit: Unit) -> Result<(), Gone> {
        if unit.parts().len() == 1 {
            self.0
                .lock()
                .unwrap()
                .extend_from_slice(unit.bytes(0).unwrap_or(&[]));
        }
        Ok(())
    }
}

fn step(mode: &str) -> FfmpegStep {
    FfmpegStep::try_from(FfmpegConfig {
        mode: Some(mode.to_string()),
        // In mode `library` too: devices are proved in it, and a chain on a device runs in it.
        worker: Some(env!("CARGO_BIN_EXE_cibucan-ffmpeg-worker").to_string()),
        ..FfmpegConfig::default()
    })
    .expect("a mode this build has")
}

/// Runs `edges` of `step` over `input` through the core's runner: the bytes made, or why it ended otherwise.
fn through(step: &FfmpegStep, edges: &[&str], input: &[u8]) -> Result<Vec<u8>, String> {
    let _doing = cibucan_ffmpeg::steps::doing(|| format!("running {edges:?}"));
    let waker = Waker::new();
    let open = Open {
        edges: edges.iter().map(ToString::to_string).collect(),
        inputs: vec![Described::new(BYTES)],
        holds: vec![Vec::<Limit>::new()],
        ..Open::default()
    };
    let run = step
        .open(open, waker.signal())
        .map_err(|why| why.message().to_string())?;
    let mut chain = Chain::new(Options::default());
    let units = input
        .chunks(64 * 1024)
        .rev()
        .map(|chunk| unit_of_vec(chunk.to_vec()))
        .collect();
    let fed = chain.feed(Box::new(Bytes(units)));
    let stage = chain.stage(
        run,
        vec![Source {
            stage: None,
            at: fed,
        }],
        waker,
    );
    let kept = Arc::new(Mutex::new(Vec::new()));
    chain.drain(
        Source {
            stage: Some(stage),
            at: 0,
        },
        Box::new(Keep(Arc::clone(&kept))),
        0,
    );
    let ended = chain
        .start()
        .map_err(|why| why.message().to_string())?
        .wait();
    if !matches!(ended, Ended::Finished) {
        return Err(format!("{ended:?}"));
    }
    Ok(core::mem::take(&mut *kept.lock().unwrap()))
}

fn library() -> FfmpegStep {
    step("library")
}

/// The first encoder of `codec` here, the processor's before a device's.
fn encoder_of(step: &FfmpegStep, codec: &str) -> Option<String> {
    step.library()
        .found()
        .ok()?
        .encoders
        .iter()
        .filter(|proven| proven.picture && proven.codec == codec)
        .min_by_key(|proven| proven.hardware)
        .map(|proven| proven.name.clone())
}

fn track<'a>(tracks: &'a [Probed], medium: &str) -> Option<&'a Probed> {
    tracks.iter().find(|track| track.medium == medium)
}

/// What a check found, for the table.
struct Row {
    name: &'static str,
    mode: &'static str,
    seconds: f64,
    pictures: usize,
    start: f64,
    end: f64,
    not_carried: String,
}

/// Runs `edges` over `input` in both modes and checks the output against the input, a picture's time being
/// `step` seconds: every picture, the same duration, sound and picture in step at the start and the end.
fn check(name: &'static str, input: &[u8], edges: &[&str], step: f64) -> Vec<Row> {
    let before = sample::probe(input).expect("the input reads back");
    let mut rows = Vec::new();
    for mode in ["library", "worker"] {
        let _doing = cibucan_ffmpeg::steps::doing(|| format!("{name} in {mode}"));
        let made = through(&self::step(mode), edges, input)
            .unwrap_or_else(|why| panic!("{name} in {mode}: {why}"));
        let after = sample::probe(&made).unwrap_or_else(|why| panic!("{name} in {mode}: {why}"));
        let not_carried: Vec<String> = before
            .iter()
            .skip(2)
            .chain(
                before
                    .iter()
                    .take(2)
                    .filter(|track| !after.iter().any(|made| made.medium == track.medium)),
            )
            .map(|track| format!("{} ({})", track.medium, track.codec))
            .collect();
        let picture = (track(&before, "picture"), track(&after, "picture"));
        let sound = (track(&before, "sound"), track(&after, "sound"));
        let mut row = Row {
            name,
            mode,
            seconds: 0.0,
            pictures: 0,
            start: 0.0,
            end: 0.0,
            not_carried: if not_carried.is_empty() {
                "-".to_string()
            } else {
                not_carried.join(", ")
            },
        };
        if let (Some(was), Some(made)) = picture {
            assert_eq!(made.count, was.count, "{name} in {mode}: every picture");
            row.pictures = made.count;
            row.seconds = made.end - made.first;
            assert!(
                (row.seconds - (was.end - was.first)).abs() <= step,
                "{name} in {mode}: {} s made of {} s",
                row.seconds,
                was.end - was.first
            );
        }
        if let (Some(was), Some(made)) = sound {
            assert_eq!(
                made.channels, was.channels,
                "{name} in {mode}: the sound's channels"
            );
            if picture.0.is_none() {
                row.seconds = made.end - made.first;
                assert!(
                    (row.seconds - (was.end - was.first)).abs() <= step,
                    "{name} in {mode}"
                );
            }
        }
        if let ((Some(pw), Some(pm)), (Some(sw), Some(sm))) = (picture, sound) {
            // Each track moved by the same time, at its start and at its end.
            row.start = (pm.first - pw.first) - (sm.first - sw.first);
            row.end = (pm.end - pw.end) - (sm.end - sw.end);
            assert!(
                row.start.abs() <= step,
                "{name} in {mode}: at the start, {} s apart",
                row.start
            );
            assert!(
                row.end.abs() <= step,
                "{name} in {mode}: at the end, {} s apart",
                row.end
            );
        }
        rows.push(row);
    }
    rows
}

fn print(rows: &[Row]) {
    for row in rows {
        eprintln!(
            "| {} | {} | {:.3} | {} | {:+.3} | {:+.3} | {} |",
            row.name, row.mode, row.seconds, row.pictures, row.start, row.end, row.not_carried
        );
    }
}

fn h264(step: &FfmpegStep) -> String {
    format!(
        "encode.{}",
        encoder_of(step, "h264").expect("an encoder of H.264 here")
    )
}

#[test]
fn an_interlaced_mpeg2_broadcast_with_ac3_5_1_in_a_transport_stream() {
    cibucan::testing::within(900, || {
        let library = library();
        let input = sample::make(
            library.library(),
            &Sample {
                encoder: Some("mpeg2video".to_string()),
                interlaced: true,
                sound_encoder: "ac3".to_string(),
                channels: 6,
                pictures: 100,
                ..Sample::new("video/mp2t", 720, 576)
            },
        )
        .expect("made");
        let probed = sample::probe(&input).expect("read");
        assert!(track(&probed, "picture").is_some_and(|picture| picture.interlaced));
        assert_eq!(track(&probed, "sound").map(|sound| sound.channels), Some(6));
        let encode = h264(&library);
        print(&check(
            "MPEG-2 interlaced, AC-3 5.1, TS",
            &input,
            &["split", "decode", &encode, "join2.video/mp2t"],
            0.04,
        ));
    });
}

#[test]
fn a_matroska_film_with_b_pictures_two_ac3_tracks_and_subtitles() {
    cibucan::testing::within(900, || {
        let library = library();
        let input = sample::make(
            library.library(),
            &Sample {
                b_frames: Some(3),
                sound_encoder: "ac3".to_string(),
                sound_tracks: 2,
                subtitles: true,
                pictures: 100,
                ..Sample::new("video/x-matroska", 640, 360)
            },
        )
        .expect("made");
        let probed = sample::probe(&input).expect("read");
        assert_eq!(probed.len(), 4, "{probed:?}");
        let encode = h264(&library);
        let rows = check(
            "H.264 B, 2 AC-3, subtitles, MKV",
            &input,
            &["split", "decode", &encode, "join2.video/x-matroska"],
            0.04,
        );
        // `join2` writes one picture and one sound track: the second sound and the subtitles are not carried.
        assert!(rows.iter().all(|row| row.not_carried.contains("subrip")));
        print(&rows);
    });
}

#[test]
fn hevc_of_ten_bits() {
    cibucan::testing::within(900, || {
        let library = library();
        let encoders: Vec<String> = library
            .library()
            .found()
            .expect("found")
            .encoders
            .iter()
            .filter(|proven| proven.picture && proven.codec == "hevc")
            .map(|proven| proven.name.clone())
            .collect();
        // The first encoder of HEVC here that codes 10 bits; what each other did, in words.
        let mut why_not = Vec::new();
        let mut input = None;
        for encoder in &encoders {
            let made = sample::make(
                library.library(),
                &Sample {
                    encoder: Some(encoder.clone()),
                    ten_bit: true,
                    ..Sample::new("video/x-matroska", 640, 360)
                },
            );
            let made = match made {
                Ok(made) => made,
                Err(why) => {
                    why_not.push(format!("`{encoder}`: {why}"));
                    continue;
                }
            };
            let probed = sample::probe(&made).expect("read");
            let layout = track(&probed, "picture").and_then(|picture| picture.layout.clone());
            if layout
                .as_deref()
                .is_some_and(|layout| layout.contains("10"))
            {
                input = Some(made);
                break;
            }
            why_not.push(format!(
                "`{encoder}` codes 8 bits alone (it made {})",
                layout.as_deref().unwrap_or("nothing")
            ));
        }
        let Some(input) = input else {
            eprintln!(
                "| HEVC 10-bit | - | unsupported here: {} |",
                if why_not.is_empty() {
                    "no encoder of HEVC in this build".to_string()
                } else {
                    why_not.join("; ")
                }
            );
            return;
        };
        let encode = h264(&library);
        print(&check(
            "HEVC 10-bit, MKV",
            &input,
            &["split", "decode", &encode, "join2.video/x-matroska"],
            0.04,
        ));
    });
}

#[test]
fn a_variable_rate() {
    cibucan::testing::within(900, || {
        let library = library();
        let input = sample::make(
            library.library(),
            &Sample {
                variable_rate: true,
                pictures: 100,
                ..Sample::new("video/x-matroska", 640, 360)
            },
        )
        .expect("made");
        let encode = h264(&library);
        print(&check(
            "variable rate, MKV",
            &input,
            &["split", "decode", &encode, "join2.video/x-matroska"],
            0.08,
        ));
    });
}

#[test]
fn sound_alone() {
    cibucan::testing::within(900, || {
        let library = library();
        let input = sample::make(
            library.library(),
            &Sample {
                picture: false,
                pictures: 100,
                ..Sample::new("audio/mp4", 0, 0)
            },
        )
        .expect("made");
        print(&check(
            "sound alone, M4A",
            &input,
            &["split", "decode", "encode.aac", "join.audio/mp4"],
            0.04,
        ));
    });
}

/// A transport stream of six seconds, places to begin at every two.
fn broadcast(library: &FfmpegStep) -> Vec<u8> {
    sample::make(
        library.library(),
        &Sample {
            pictures: 150,
            ..Sample::new("video/mp2t", 640, 360)
        },
    )
    .expect("made")
}

#[test]
fn a_file_cut_off_in_the_middle() {
    cibucan::testing::within(900, || {
        let library = library();
        let whole = broadcast(&library);
        let cut = &whole[..(whole.len() / 2) / 188 * 188 + 100];
        let encode = h264(&library);
        print(&check(
            "TS cut off in the middle",
            cut,
            &["split", "decode", &encode, "join2.video/mp2t"],
            0.04,
        ));
    });
}

#[test]
fn a_stream_joined_in_the_middle() {
    cibucan::testing::within(900, || {
        let library = library();
        let whole = broadcast(&library);
        let joined = &whole[(whole.len() / 2) / 188 * 188..];
        let encode = h264(&library);
        print(&check(
            "TS joined in the middle",
            joined,
            &["split", "decode", &encode, "join2.video/mp2t"],
            0.04,
        ));
    });
}

#[test]
fn every_encoder_of_h264_here_writes_into_a_container() {
    cibucan::testing::within(900, || {
        let library = library();
        let input = sample::make(
            library.library(),
            &Sample {
                pictures: 100,
                ..Sample::new("video/mp2t", 640, 360)
            },
        )
        .expect("made");
        let encoders: Vec<String> = library
            .library()
            .found()
            .expect("found")
            .encoders
            .iter()
            .filter(|proven| proven.picture && proven.codec == "h264")
            .map(|proven| format!("encode.{}", proven.name))
            .collect();
        for encode in &encoders {
            for join in ["join2.video/mp2t", "join2.video/x-matroska"] {
                let _doing = cibucan_ffmpeg::steps::doing(|| format!("{encode} into {join}"));
                let made = through(&library, &["split", "decode", encode, join], &input)
                    .unwrap_or_else(|why| panic!("{encode} into {join}: {why}"));
                let probed = sample::probe(&made).expect("read");
                let pictures = track(&probed, "picture").map_or(0, |picture| picture.count);
                assert_eq!(pictures, 100, "{encode} into {join}: every picture");
                eprintln!("| {encode} | {join} | {pictures} of 100 |");
            }
        }
    });
}

/// Pictures of about a megabyte each (1080p noise at 10 Mbit a picture): more than this machine's D3D11 decoder
/// takes in one buffer ("hardware accelerator failed to decode picture", from the `ffmpeg` program too). The
/// decoder goes on in memory, and the run ends with every picture. The encoder is the processor's: this machine's
/// device encoder of H.264 stops answering on these pictures, under the `ffmpeg` program as well.
#[test]
fn pictures_too_large_for_the_device_go_on_in_memory() {
    cibucan::testing::within(600, || {
        let library = library();
        let found = library.library().found().expect("found");
        let Some(device) = found
            .devices
            .iter()
            .find(|device| device.decodes.iter().any(|codec| codec == "h264"))
        else {
            eprintln!("no device decodes H.264 here");
            return;
        };
        let input = sample::make(
            library.library(),
            &Sample {
                rate: 30,
                pictures: 60,
                busy: true,
                bit_rate: Some(10_000_000),
                ..Sample::new("video/mp2t", 1920, 1080)
            },
        )
        .expect("made");
        let decode = format!("decode.{}", device.kind);
        let encode = h264(&library);
        for mode in ["library", "worker"] {
            let _doing = cibucan_ffmpeg::steps::doing(|| format!("{decode} {encode} in {mode}"));
            let made = through(
                &step(mode),
                &["split", &decode, &encode, "join2.video/mp2t"],
                &input,
            )
            .unwrap_or_else(|why| panic!("{decode} {encode} in {mode}: {why}"));
            let probed = sample::probe(&made).expect("read");
            let pictures = track(&probed, "picture").map_or(0, |picture| picture.count);
            assert_eq!(pictures, 60, "{decode} {encode} in {mode}: every picture");
        }
    });
}
