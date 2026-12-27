//! Byte sessions on the engine's libraries, in this process and in the worker, over inputs the libraries make: what a
//! session does with sound of six channels, pixels that are not square, a turn, and a size that changes.

#![cfg(feature = "library")]

use core::time::Duration;
use std::io::Write as _;

use cibucan_ffmpeg::steps::Library;
use cibucan_ffmpeg::steps::sample::{self, Probed, Sample};
use cibucan_ffmpeg::{FfmpegConfig, FfmpegConverter};
use cibucan_media::limits::{Limits, MAX_CHANNELS, MAX_HEIGHT, MAX_WIDTH};
use cibucan_media::testing::drive;
use cibucan_media::{ByteConverter, Spec};

const TS: &str = "video/mp2t";
const MP4: &str = "video/mp4";

fn engine(mode: &str, hardware: &str) -> FfmpegConverter {
    FfmpegConverter::try_from(FfmpegConfig {
        mode: Some(mode.to_string()),
        worker: (mode == "worker").then(|| env!("CARGO_BIN_EXE_cibucan-ffmpeg-worker").to_string()),
        hardware: hardware.to_string(),
        ..FfmpegConfig::default()
    })
    .expect("a mode this build has")
}

fn made(sample: &Sample) -> Vec<u8> {
    let library = Library::proving(None, Duration::from_secs(20));
    sample::make(&library, sample).expect("a sample")
}

fn spec(from: &str, to: &str, limits: Limits) -> Spec {
    Spec {
        from: from.to_string(),
        to: to.to_string(),
        limits,
        ..Spec::default()
    }
}

/// What a session of `engine` makes of `input`, or why it failed.
fn session(engine: &FfmpegConverter, spec: Spec, input: &[u8]) -> Result<Vec<u8>, String> {
    let mut session = engine.open(spec).map_err(|why| why.to_string())?;
    drive(&mut *session, input, Duration::from_secs(60)).map_err(|why| why.to_string())
}

/// The tracks a session makes of `input`, the same in both modes.
fn converted(spec: &Spec, input: &[u8]) -> Vec<Probed> {
    let [library, worker] = ["library", "worker"].map(|mode| {
        let output = session(&engine(mode, "off"), spec.clone(), input);
        let output = output.unwrap_or_else(|why| panic!("{mode}: {why}"));
        sample::probe(&output).unwrap_or_else(|why| panic!("{mode}: {why}"))
    });
    assert_eq!(library, worker, "the two modes make the same");
    library
}

fn typed(container: &str, codecs: &str) -> String {
    format!("{container}; codecs=\"{codecs}\"")
}

/// A film of `sample` with no sound.
fn silent(sample: Sample) -> Sample {
    Sample {
        sound: false,
        ..sample
    }
}

#[test]
fn six_channels_of_ac3_are_mixed_to_stereo_aac() {
    let input = made(&Sample {
        sound_encoder: "ac3".to_string(),
        channels: 6,
        ..Sample::new(TS, 320, 180)
    });
    let sound = |tracks: &[Probed]| tracks.iter().find(|t| t.medium == "sound").cloned();
    let given = sound(&sample::probe(&input).expect("read")).expect("sound");
    assert_eq!((given.codec.as_str(), given.channels), ("ac3", 6));
    let tracks = converted(
        &spec(
            &typed(TS, "avc1, ac-3"),
            &typed(TS, "avc1, mp4a.40.2"),
            Limits::new().with(MAX_CHANNELS, 2),
        ),
        &input,
    );
    let sound = sound(&tracks).expect("sound");
    assert_eq!((sound.codec.as_str(), sound.channels), ("aac", 2));
    let (long, was) = (sound.end - sound.first, given.end - given.first);
    assert!((long - was).abs() < 0.1, "{long} s of {was} s");
}

#[test]
fn pixels_that_are_not_square_are_scaled_in_the_shape_they_are_shown_in() {
    let input = made(&silent(Sample {
        pixel_aspect: Some((64, 45)),
        ..Sample::new(MP4, 720, 576)
    }));
    assert_eq!(
        sample::probe(&input).expect("read")[0].pixel_aspect,
        Some((64, 45))
    );
    let limits = Limits::new().with(MAX_WIDTH, 640);
    let tracks = converted(
        &spec(&typed(MP4, "avc1"), &typed(MP4, "avc1"), limits),
        &input,
    );
    let picture = &tracks[0];
    assert_eq!(
        (picture.width, picture.height, picture.pixel_aspect),
        (640, 360, None)
    );
    assert_eq!(picture.count, 50);
}

#[test]
fn a_picture_marked_to_be_turned_is_upright_when_encoded_and_keeps_its_mark_when_handed_on() {
    let input = made(&silent(Sample {
        rotation: Some(90),
        ..Sample::new(MP4, 320, 240)
    }));
    let (from, to) = (typed(MP4, "avc1"), typed(MP4, "avc1"));
    let turned = |limits| {
        let tracks = converted(&spec(&from, &to, limits), &input);
        (tracks[0].width, tracks[0].height, tracks[0].rotation)
    };
    assert_eq!(
        turned(Limits::new().with(MAX_HEIGHT, 160)),
        (120, 160, None)
    );
    assert_eq!(turned(Limits::new()), (320, 240, Some(90)));
}

#[test]
fn a_size_that_changes_goes_on_in_a_transport_stream_and_in_an_mp4_at_its_first_size() {
    let h264 = ["libx264", "libopenh264"];
    if h264
        .iter()
        .all(|name| ffmpeg_next::encoder::find_by_name(name).is_none())
    {
        // Written to the error stream itself, which is not held back from a test that passes.
        let _ = writeln!(std::io::stderr(), "not run: there is no {h264:?} here");
        return;
    }
    let input = made(&silent(Sample {
        then: Some((160, 120)),
        ..Sample::new(TS, 320, 240)
    }));
    let changes = [(320, 240), (160, 120)];
    assert_eq!(sample::probe(&input).expect("read")[0].sizes, changes);
    // Under both sizes: the picture is encoded, and neither is scaled.
    let limits = || Limits::new().with(MAX_HEIGHT, 480);
    let from = typed("video/mp2t", "mp4v");
    let to_ts = spec(&from, &typed(TS, "avc1"), limits());
    let tracks = converted(&to_ts, &input);
    assert_eq!(tracks[0].sizes, changes);
    assert_eq!(tracks[0].count, 50);

    // An MP4 says its size once: the later pictures are fitted into the first.
    let to_mp4 = spec(&from, &typed(MP4, "avc1"), limits());
    let tracks = converted(&to_mp4, &input);
    assert_eq!(tracks[0].sizes, [(320, 240)]);
    assert_eq!(tracks[0].count, 50);
}

#[test]
fn a_device_that_proved_itself_converts_in_the_worker() {
    let engine = engine("worker", "automatic");
    let Some(device) = engine.devices().first().cloned() else {
        eprintln!("no device proved itself here: nothing is tested");
        return;
    };
    let input = made(&Sample::new(TS, 640, 360));
    let from = typed(TS, "avc1, mp4a.40.2");
    let limits = Limits::new().with(MAX_HEIGHT, 180);
    let mut session = engine
        .open(spec(&from, &typed(TS, "avc1, mp4a.40.2"), limits))
        .expect("a session");
    let output = drive(&mut *session, &input, Duration::from_secs(60)).expect("converted");
    let on = session.info().expect("its info").device;
    let failed = engine.abilities().expect("an answer").failed;
    assert_eq!(on, Some(device), "{failed:?}");
    let tracks = sample::probe(&output).expect("read");
    assert_eq!((tracks[0].width, tracks[0].height), (320, 180));
    assert_eq!(tracks[0].count, 50);
}
