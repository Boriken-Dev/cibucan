//! Conversions of a broadcast run each way there is to run one. `CIBUCAN_TEST_FFMPEG`, naming `ffmpeg`, has them
//! run by the command as well; `CIBUCAN_TEST_MODES` (a list, by commas) keeps some of the ways.

// Each test uses its own part of this.
#![allow(dead_code)]

use core::time::Duration;
use std::io::Write as _;
use std::time::Instant;

use cibucan_ffmpeg::{Ffmpeg, FfmpegConfig, FfmpegConverter};
use cibucan_media::formats::codec::{AAC, AC3, H264, HEVC, MPEG2};
use cibucan_media::formats::tag_of;
use cibucan_media::limits::MAX_HEIGHT;
use cibucan_media::{ByteConverter, Spec, StreamSpec, readiness};

use crate::broadcast;

/// The H.264 encoders these builds may have; the second makes no fields and writes no captions.
pub const H264_ENCODERS: &[&str] = &["libx264", "libopenh264"];
pub const X264: &[&str] = &["libx264"];
pub const HEVC_ENCODERS: &[&str] = &["libx265", "libkvazaar"];

/// How long a live conversion is left quiet before what it gave is judged.
pub const QUIET: Duration = Duration::from_secs(5);

/// The program that runs the command's conversions.
pub fn program() -> String {
    std::env::var("CIBUCAN_TEST_FFMPEG").unwrap_or_else(|_| "ffmpeg".to_string())
}

/// The ways there are to run a conversion here: the command is one only where there is a program to run.
pub fn ways() -> Vec<&'static str> {
    let mut ways = vec!["library", "worker"];
    if std::env::var_os("CIBUCAN_TEST_FFMPEG").is_some() {
        ways.push("command");
    }
    if let Ok(kept) = std::env::var("CIBUCAN_TEST_MODES") {
        ways.retain(|way| kept.split(',').any(|named| named == *way));
    }
    ways
}

/// An engine that runs conversions as `way` says, on the processor unless `change` says otherwise.
pub fn engine(way: &str, change: impl FnOnce(&mut FfmpegConfig)) -> FfmpegConverter {
    let worker = env!("CARGO_BIN_EXE_cibucan-ffmpeg-worker").to_string();
    let mut config = FfmpegConfig {
        ffmpeg: program(),
        mode: Some(way.to_string()),
        worker: (way == "worker").then_some(worker),
        hardware: "off".to_string(),
        ..FfmpegConfig::default()
    };
    change(&mut config);
    let engine = FfmpegConverter::try_from(config).expect("a mode this build has");
    assert_eq!(engine.mode(), way);
    engine
}

/// Says that something was not tried. Written to the error stream itself, which the test harness does not hold back
/// from a test that passes.
pub fn not_run(what: &str) {
    let _ = writeln!(std::io::stderr(), "not run: {what}");
}

/// The picture codecs a test has `way` make. H.264 takes one of `encoders`, in the program for the command and in
/// these libraries otherwise, and is said not to have been tried where there is none.
pub fn made_codecs(way: &str, encoders: &[&str]) -> Vec<&'static str> {
    if makes(way, "H.264", encoders) {
        vec![MPEG2, H264]
    } else {
        vec![MPEG2]
    }
}

/// HEVC, when `way` has an encoder of it, as [`made_codecs`] finds H.264's.
pub fn made_hevc(way: &str) -> Option<&'static str> {
    makes(way, "HEVC", HEVC_ENCODERS).then_some(HEVC)
}

/// Whether `way` has one of `encoders`; that `codec` was not tried is said when it has none.
fn makes(way: &str, codec: &str, encoders: &[&str]) -> bool {
    let has = if way == "command" {
        let names = Ffmpeg::new(&program()).encoder_names();
        let names = names.expect("the program says its encoders");
        names.iter().any(|name| encoders.contains(&name.as_str()))
    } else {
        broadcast::encoder_of(encoders).is_some()
    };
    if !has {
        let wanted = encoders.join(" or ");
        not_run(&format!("{way} into {codec}: there is no {wanted} here"));
    }
    has
}

/// A transport stream of a picture and a sound, as a format says it.
pub fn ts(picture: &str, sound: &str) -> String {
    format!(
        "video/mp2t; codecs=\"{}, {}\"",
        tag_of(picture),
        tag_of(sound)
    )
}

/// The same in MP4.
pub fn mp4(picture: &str, sound: &str) -> String {
    format!(
        "video/mp4; codecs=\"{}, {}\"",
        tag_of(picture),
        tag_of(sound)
    )
}

pub fn spec(from: String, to: String) -> Spec {
    Spec {
        from,
        to,
        stream: Some(StreamSpec::default()),
        ..Spec::default()
    }
}

pub fn stream(spec: &mut Spec) -> &mut StreamSpec {
    spec.stream.get_or_insert_with(StreamSpec::default)
}

/// A broadcast with a picture of `of` and AC-3, made into `codec` and AAC in a transport stream. A picture already
/// in `codec` is held to its own height, so that it is encoded again and not copied.
pub fn into_codec(of: &str, codec: &str) -> Spec {
    let mut spec = spec(ts(of, AC3), ts(codec, AAC));
    if of == codec {
        spec.limits.set(MAX_HEIGHT, u64::from(broadcast::HEIGHT));
    }
    spec
}

/// An MPEG-2 broadcast made smaller, into `codec`.
pub fn smaller(codec: &str) -> Spec {
    let mut spec = into_codec(MPEG2, codec);
    spec.limits.set(MAX_HEIGHT, 240);
    spec
}

/// Gives a conversion `input` and answers what it made, or why it stopped. With `ends` the input then ends; without,
/// the stream is a live one that goes quiet, and what had come after `quiet` of nothing is answered.
pub fn run(
    engine: &FfmpegConverter,
    spec: Spec,
    input: &[u8],
    ends: bool,
    quiet: Duration,
) -> Result<Vec<u8>, String> {
    let why = |failed: cibucan_media::guatiao::library::ProviderError| failed.message().to_string();
    let mut session = engine.open(spec).map_err(why)?;
    let mut output = Vec::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let (mut written, mut ended) = (0, false);
    let began = Instant::now();
    let mut heard = Instant::now();
    loop {
        assert!(began.elapsed() < Duration::from_secs(120), "no end");
        let offering = written < input.len() || (ends && !ended);
        let interest = readiness::READABLE | if offering { readiness::WRITABLE } else { 0 };
        let state = session.poll(interest, 100).map_err(why)?;
        if offering && state & readiness::WRITABLE != 0 {
            if written < input.len() {
                let chunk = &input[written..input.len().min(written + 32 * 1024)];
                let taken = session.write(chunk).map_err(why)?;
                if taken > 0 {
                    written += usize::try_from(taken).expect("what was taken");
                    heard = Instant::now();
                }
            } else {
                session.end_input().map_err(why)?;
                ended = true;
            }
        }
        if state & readiness::READABLE != 0 {
            let read = session.read(&mut buffer).map_err(why)?;
            output.extend_from_slice(&buffer[..usize::try_from(read).expect("what was read")]);
            heard = Instant::now();
        } else if state & readiness::ENDED != 0 {
            return Ok(output);
        }
        if !ends && written == input.len() && heard.elapsed() > quiet {
            return Ok(output);
        }
    }
}

/// What a conversion made of `input`, which then ends, with it read back; or why there is nothing to read.
pub fn made_by(
    engine: &FfmpegConverter,
    spec: Spec,
    input: &[u8],
) -> Result<(Vec<u8>, broadcast::Read), String> {
    let made = run(engine, spec, input, true, QUIET).map_err(|why| format!("stopped: {why}"))?;
    let read = broadcast::read(&made)?;
    Ok((made, read))
}

/// What the program map of a broadcast of one picture and one sound lists.
pub fn mapped(picture: u8, sound: u8) -> Vec<broadcast::Listed> {
    vec![
        broadcast::listed(broadcast::VIDEO_PID, picture),
        broadcast::listed(broadcast::SOUND_PID, sound),
    ]
}

/// A broadcast of `pictures` with AC-3 sound as long.
pub fn with_sound(pictures: broadcast::Pictures) -> Vec<u8> {
    let mut units = broadcast::pictures(pictures);
    let sound = broadcast::sound("ac3", broadcast::SOUND_PID, pictures.from, pictures.to);
    units.extend(sound);
    broadcast::transport(
        &[(0, mapped(broadcast::MPEG2_TYPE, broadcast::AC3_TYPE))],
        &units,
    )
}
