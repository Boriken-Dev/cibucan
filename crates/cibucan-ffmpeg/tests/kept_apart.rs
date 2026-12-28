//! What is kept of a proof is the worker's that made it, and a proof that could not be asked is said and asked
//! again. The stand-in program is the worker here. What was proved is the process's, so these are a program of their
//! own; each test has workers of its own, and asks in an order it sets.

#![cfg(feature = "library")]

mod support;

use std::path::{Path, PathBuf};

use cibucan::testing::Folder;
use cibucan_ffmpeg::{FfmpegConfig, FfmpegConverter, FfmpegStep};
use cibucan_media::{Abilities, ByteConverter};

fn worker(name: &str, config: &str) -> (Folder, PathBuf) {
    let directory = Folder::new(&format!("apart-{name}"));
    let program = directory.join(format!("worker{}", std::env::consts::EXE_SUFFIX));
    support::place(env!("CARGO_BIN_EXE_cibucan-ffmpeg-standin"), &program);
    std::fs::write(directory.join("standin.cfg"), config).expect("its configuration");
    (directory, program)
}

fn config(worker: &Path) -> FfmpegConfig {
    FfmpegConfig {
        mode: Some("worker".to_string()),
        worker: Some(worker.to_string_lossy().into_owned()),
        ..FfmpegConfig::default()
    }
}

fn offers(abilities: &Abilities, device: &str) -> bool {
    let offered = |ability: &cibucan_media::Ability| {
        ability.devices.iter().any(|offered| offered.id == device)
    };
    abilities.abilities.iter().any(offered)
}

/// Whether the libraries here list the encoder these tests are about.
fn listed() -> bool {
    let listed = cibucan_ffmpeg::library::encodes("h264_nvenc");
    if !listed {
        eprintln!("the libraries here list no `h264_nvenc`");
    }
    listed
}

#[test]
fn what_one_worker_proved_does_not_answer_for_another() {
    cibucan::testing::within(120, || {
        if !listed() {
            return;
        }
        let (_one, first) = worker("first", "refuses=h264_nvenc,hevc_nvenc,av1_nvenc\n");
        let (_two, second) = worker("second", "");
        let refusing = FfmpegConverter::new(config(&first));
        assert!(!offers(&refusing.abilities().expect("an answer"), "cuda:0"));
        let other = FfmpegConverter::new(config(&second));
        assert!(offers(&other.abilities().expect("an answer"), "cuda:0"));
        assert!(!offers(&refusing.abilities().expect("an answer"), "cuda:0"));
    });
}

#[test]
fn a_proof_that_could_not_be_asked_is_said_and_asked_again() {
    cibucan::testing::within(120, || {
        if !listed() {
            return;
        }
        // It answers that it runs, and is gone at the first proof of this encoder.
        let (folder, program) = worker("unasked", "breaks=h264_nvenc\n");
        let engine = FfmpegConverter::new(config(&program));
        let abilities = engine.abilities().expect("an answer");
        assert_eq!(abilities.why, None);
        let path = program.display().to_string();
        let said = abilities.failed.iter().any(|failure| {
            failure.device == "cuda:0"
                && failure.tried == "encode h264"
                && failure.reason.contains(&path)
                && failure.reason.contains("does not run")
        });
        assert!(said, "{:?}", abilities.failed);

        std::fs::write(folder.join("standin.cfg"), "").expect("its configuration");
        let abilities = engine.abilities().expect("an answer");
        assert!(offers(&abilities, "cuda:0"));
        assert!(abilities.failed.is_empty(), "{:?}", abilities.failed);
    });
}

#[test]
fn what_is_found_with_a_proof_that_could_not_be_asked_is_not_kept() {
    cibucan::testing::within(120, || {
        if !listed() {
            return;
        }
        let nvenc = "encode.h264_nvenc";
        // Both of what keeps a finding: the edges, and everything.
        let (folder, program) = worker("edges", "breaks=h264_nvenc\n");
        let step = FfmpegStep::new(config(&program));
        let edges = step.library().edges().expect("an answer");
        assert!(edges.edges.is_empty(), "{:?}", edges.edges);
        let why = edges.why.expect("why");
        assert!(why.contains("does not run"), "{why}");
        std::fs::write(folder.join("standin.cfg"), "").expect("its configuration");
        let edges = step.library().edges().expect("an answer");
        assert!(
            edges.edges.iter().any(|edge| edge.name == nvenc),
            "{:?}",
            edges.why
        );

        let (folder, program) = worker("found", "breaks=h264_nvenc\n");
        let step = FfmpegStep::new(config(&program));
        let why = step.library().found().expect_err("not all was asked");
        assert!(why.contains("does not run"), "{why}");
        std::fs::write(folder.join("standin.cfg"), "").expect("its configuration");
        let found = step.library().found().expect("found");
        assert!(found.encoders.iter().any(|have| have.name == "h264_nvenc"));
    });
}
