//! The engine's steps on its libraries through its provider, in this process and in the worker: what a host sees.

#![cfg(feature = "library")]

extern crate alloc;

use alloc::sync::Arc;
use std::sync::Mutex;

use cibucan::guatiao::library::ProviderError;
use cibucan::model::{Described, Limit, Open, compare};
use cibucan::run::{Chain, Drain, Ended, Feed, Gone, Options, Waker};
use cibucan::unit::{Slots, Unit, unit_of_vec};
use cibucan::{BYTES, Source, Step};
use cibucan_ffmpeg::steps::sample::{self, Sample};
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

#[derive(Default)]
struct Kept {
    bytes: Vec<u8>,
    units: usize,
}

struct Keep(Arc<Mutex<Kept>>);

impl Drain for Keep {
    fn take(&mut self, _output: u32, unit: Unit) -> Result<(), Gone> {
        let mut kept = self.0.lock().unwrap();
        kept.units += 1;
        if unit.parts().len() == 1 {
            kept.bytes.extend_from_slice(unit.bytes(0).unwrap_or(&[]));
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

/// Runs `edges` of `step` over `input`, through the core's runner.
fn through(step: &FfmpegStep, edges: &[&str], holds: Vec<Limit>, input: &[u8]) -> Kept {
    let waker = Waker::new();
    let open = Open {
        edges: edges.iter().map(ToString::to_string).collect(),
        inputs: vec![Described::new(BYTES)],
        holds: vec![holds],
        ..Open::default()
    };
    let run = step.open(open, waker.signal()).expect("opened");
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
    let kept = Arc::new(Mutex::new(Kept::default()));
    chain.drain(
        Source {
            stage: Some(stage),
            at: 0,
        },
        Box::new(Keep(Arc::clone(&kept))),
        0,
    );
    let ended = chain.start().expect("started").wait();
    assert!(matches!(ended, Ended::Finished), "{ended:?}");
    core::mem::take(&mut *kept.lock().unwrap())
}

#[test]
fn the_steps_are_offered_beside_the_byte_sessions_and_join_as_one() {
    cibucan::testing::within(600, || {
        let step = step("library");
        let edges = step.edges().expect("edges").edges;
        for name in [
            "split",
            "decode",
            "filter.picture",
            "filter.sound",
            "join2.video/mp4",
        ] {
            assert!(edges.iter().any(|edge| edge.name == name), "no `{name}`");
        }
        assert!(edges.iter().any(|edge| edge.name.starts_with("encode.")));
        assert!(edges.iter().any(|edge| edge.name.starts_with("ability")));
        let steps: Vec<_> = edges
            .iter()
            .filter(|edge| !edge.name.starts_with("ability"))
            .collect();
        assert!(
            steps
                .iter()
                .all(|edge| edge.joins.as_deref() == Some("ffmpeg"))
        );
    });
}

#[test]
fn a_whole_chain_runs_in_this_process_and_in_the_worker_alike() {
    cibucan::testing::within(600, || {
        let library = step("library");
        let input = sample::make(library.library(), &Sample::new("video/mp2t", 640, 360))
            .expect("a sample");
        let encoder = library
            .library()
            .found()
            .expect("found")
            .encoders
            .iter()
            .find(|proven| proven.picture && proven.codec == "h264" && !proven.hardware)
            .map(|proven| format!("encode.{}", proven.name))
            .expect("an encoder of H.264 on the processor");
        let edges = [
            "split",
            "decode",
            "filter.picture",
            encoder.as_str(),
            "join2.video/mp2t",
        ];
        let holds = vec![Limit::new("height", compare::AT_MOST, 240_u64)];
        for mode in ["library", "worker"] {
            let made = through(&step(mode), &edges, holds.clone(), &input);
            assert!(
                made.bytes.len() > 10_000,
                "{mode}: {} bytes",
                made.bytes.len()
            );
            // Decoded again here: every picture is there.
            let decoded = through(&library, &["split", "decode"], Vec::new(), &made.bytes);
            assert_eq!(decoded.units, 50, "{mode}");
        }
    });
}

#[test]
fn a_worker_that_fails_says_why() {
    cibucan::testing::within(600, || {
        let step = step("worker");
        let waker = Waker::new();
        let open = Open {
            edges: vec!["split".to_string(), "join2.video/mp4".to_string()],
            inputs: vec![Described::new(BYTES)],
            ..Open::default()
        };
        let run = step.open(open, waker.signal()).expect("opened");
        let mut chain = Chain::new(Options::default());
        let fed = chain.feed(Box::new(Bytes(vec![unit_of_vec(
            b"not a container at all".repeat(100),
        )])));
        let stage = chain.stage(
            run,
            vec![Source {
                stage: None,
                at: fed,
            }],
            waker,
        );
        let kept = Arc::new(Mutex::new(Kept::default()));
        chain.drain(
            Source {
                stage: Some(stage),
                at: 0,
            },
            Box::new(Keep(kept)),
            0,
        );
        match chain.start().expect("started").wait() {
            Ended::Failed { error, .. } => assert!(!error.message().is_empty()),
            other => panic!("{other:?}"),
        }
    });
}
