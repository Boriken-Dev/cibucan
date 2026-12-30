//! `split` to `still.image/jpeg` in the worker: the picture this process gives, though the film goes on after it.

#![cfg(feature = "library")]

use core::time::Duration;
use std::time::Instant;

use cibucan::guatiao::Map;
use cibucan::model::{Described, Limit, Open, compare};
use cibucan::run::Waker;
use cibucan::unit::{Slots, unit_of_vec};
use cibucan::{BYTES, RunHandle, Step};
use cibucan_ffmpeg::steps::Library;
use cibucan_ffmpeg::steps::sample::{self, Sample};
use cibucan_ffmpeg::{FfmpegConfig, FfmpegStep};

fn still(mode: &str, film: &[u8]) -> (Vec<u8>, usize) {
    let step = FfmpegStep::new(FfmpegConfig {
        mode: Some(mode.to_string()),
        worker: Some(env!("CARGO_BIN_EXE_cibucan-ffmpeg-worker").to_string()),
        ..FfmpegConfig::default()
    });
    let edges = ["split", "decode", "filter.picture", "still.image/jpeg"];
    let offered = step.edges().expect("edges").edges;
    for name in edges {
        assert!(offered.iter().any(|edge| edge.name == name), "{name}");
    }
    let mut options = Map::new();
    options.set("after_ms", 500u64);
    let open = Open {
        edges: edges.map(String::from).to_vec(),
        inputs: vec![Described::new(BYTES)],
        holds: vec![vec![
            Limit::new("width", compare::AT_MOST, 160u32),
            Limit::exactly("layout", "yuv420p"),
        ]],
        options,
        ..Open::default()
    };
    let waker = Waker::new();
    let mut run = RunHandle::new(step.open(open, waker.signal()).expect("opened"));
    let (mut into, mut out) = (Slots::new(1), Slots::new(4));
    let mut left = film.chunks(16 * 1024);
    let mut fed = 0;
    let mut made = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    // The input is never ended: the still is what ends the run.
    loop {
        assert!(Instant::now() < deadline, "it never ended");
        if into.is_empty()
            && let Some(chunk) = left.next()
        {
            assert!(into.put(unit_of_vec(chunk.to_vec())).is_ok());
            fed += 1;
        }
        run.offer(0, &mut into).expect("offered");
        let moved = run.pull(0, &mut out).expect("pulled");
        while let Some(unit) = out.take() {
            made.extend_from_slice(unit.bytes(0).expect("bytes"));
        }
        if moved.ended {
            return (made, fed);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_worker_gives_the_picture_this_process_does_and_ends_before_its_input() {
    let film = sample::make(
        &Library::default(),
        &Sample {
            busy: true,
            pictures: 500,
            bit_rate: Some(8_000_000),
            ..Sample::new("video/x-matroska", 640, 360)
        },
    )
    .expect("a film");
    let units = film.len().div_ceil(16 * 1024);
    let (here, _) = still("library", &film);
    let (there, fed) = still("worker", &film);
    assert_eq!(here.get(..3), Some(&[0xFF, 0xD8, 0xFF][..]));
    assert!(here == there, "the same picture");
    assert!(fed < units, "{fed} of {units} units were read");
}
