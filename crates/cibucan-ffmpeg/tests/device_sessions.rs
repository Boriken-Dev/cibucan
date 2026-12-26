//! Sessions on a device that proved itself on the libraries, run in the worker: here a stand-in for it, which proves
//! every candidate and then stops answering, or fails. The session goes on on the processor, and the device is not
//! offered again. What was found is the process's, so these are a program of their own.

#![cfg(feature = "library")]

use core::time::Duration;
use std::path::PathBuf;
use std::time::Instant;

use cibucan_ffmpeg::steps::Library;
use cibucan_ffmpeg::steps::sample::{self, Sample};
use cibucan_ffmpeg::{FfmpegConfig, FfmpegConverter};
use cibucan_media::limits::{Limits, MAX_HEIGHT};
use cibucan_media::testing::drive;
use cibucan_media::{ByteConverter, Spec};

/// The stand-in as the worker, alone in a directory with its configuration beside it.
fn worker(name: &str, config: &str) -> PathBuf {
    let directory =
        std::env::temp_dir().join(format!("cibucan-devices-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("a directory");
    let program = directory.join(format!("worker{}", std::env::consts::EXE_SUFFIX));
    let _ = std::fs::remove_file(&program);
    let standin = env!("CARGO_BIN_EXE_cibucan-ffmpeg-standin");
    #[cfg(unix)]
    std::os::unix::fs::symlink(standin, &program).expect("the stand-in linked");
    #[cfg(not(unix))]
    std::fs::copy(standin, &program).expect("the stand-in copied");
    std::fs::write(directory.join("standin.cfg"), config).expect("its configuration");
    program
}

fn engine(mode: &str, worker: &std::path::Path) -> FfmpegConverter {
    FfmpegConverter::try_from(FfmpegConfig {
        mode: Some(mode.to_string()),
        worker: Some(worker.to_string_lossy().into_owned()),
        quiet_ms: Some(1500),
        ..FfmpegConfig::default()
    })
    .expect("a configuration")
}

fn smaller() -> Spec {
    Spec {
        from: "video/mp2t; codecs=\"avc1, mp4a.40.2\"".to_string(),
        to: "video/mp2t; codecs=\"avc1\"".to_string(),
        limits: Limits::new().with(MAX_HEIGHT, 90),
        ..Spec::default()
    }
}

/// Two seconds of a transport stream, made with no worker.
fn input() -> Vec<u8> {
    let library = Library::proving(None, Duration::from_secs(20));
    sample::make(&library, &Sample::new("video/mp2t", 320, 180)).expect("made")
}

/// Runs a session of `engine` whose device does not convert, and answers what came of it.
fn goes_on(engine: &FfmpegConverter, input: &[u8], why: &str) -> Option<Vec<u8>> {
    let Some(device) = engine.devices().first().cloned() else {
        eprintln!("the libraries here have no encoder of a device: nothing is proved");
        return None;
    };
    let mut session = engine.open(smaller()).expect("a session");
    let on = |session: &mut dyn cibucan_media::Session| session.info().expect("its info").device;
    assert_eq!(on(&mut *session), Some(device.clone()));
    let output = drive(&mut *session, input, Duration::from_secs(60)).expect("converted");
    assert_eq!(on(&mut *session).as_deref(), Some("software"));
    let abilities = engine.abilities().expect("an answer");
    let failure = abilities
        .failed
        .iter()
        .find(|failure| failure.device == device);
    let failure = failure.expect("the device's failure is told");
    assert!(failure.reason.contains(why), "{}", failure.reason);
    let offered = |ability: &cibucan_media::Ability| {
        ability.devices.iter().any(|offered| offered.id == device)
    };
    assert!(
        !abilities.abilities.iter().any(offered),
        "not offered again"
    );
    Some(output)
}

#[test]
fn a_device_that_stops_answering_is_left_in_its_time_and_the_processor_goes_on() {
    let input = input();
    let silent = worker("silent", "device=silent\n");
    let began = Instant::now();
    // The processor's conversion is the stand-in's as well: a copy.
    if let Some(output) = goes_on(&engine("worker", &silent), &input, "for 1.5 s") {
        assert_eq!(output, input);
        assert!(began.elapsed() < Duration::from_secs(30));
    }
}

#[test]
fn a_device_runs_in_the_worker_in_mode_library_too_and_this_process_goes_on() {
    let input = input();
    let fails = worker("fails", "device=fails\n");
    if let Some(output) = goes_on(&engine("library", &fails), &input, "the device is gone") {
        let tracks = sample::probe(&output).expect("a transport stream");
        assert_eq!((tracks[0].codec.as_str(), tracks[0].height), ("h264", 90));
        assert_eq!(tracks[0].count, 50);
    }
}
