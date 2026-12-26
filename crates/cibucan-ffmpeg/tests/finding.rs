//! How long finding takes here, cold: in a process of its own, each candidate that is not FFmpeg's own code on the
//! processor proved in the worker, one process a proof, and on threads of this process. Run alone, with
//! `--ignored --nocapture`, to read the times.

#![cfg(feature = "library")]

use std::path::PathBuf;
use std::time::Instant;

use cibucan_ffmpeg::steps::{DEADLINE, Library};

fn worker() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_cibucan-ffmpeg-worker"))
}

#[test]
#[ignore = "measures this machine; run alone"]
fn how_long_finding_takes_with_the_worker() {
    let began = Instant::now();
    let found = Library::proving(Some(worker()), DEADLINE)
        .found()
        .map(|found| {
            (
                found.encoders.len(),
                found.devices.len(),
                found.failed.len(),
            )
        });
    eprintln!("with the worker: {:?}, {found:?}", began.elapsed());
}

#[test]
#[ignore = "measures this machine; run alone"]
fn how_long_finding_takes_on_threads() {
    let began = Instant::now();
    let found = Library::proving(None, DEADLINE).found().map(|found| {
        (
            found.encoders.len(),
            found.devices.len(),
            found.failed.len(),
        )
    });
    eprintln!("on threads: {:?}, {found:?}", began.elapsed());
}
