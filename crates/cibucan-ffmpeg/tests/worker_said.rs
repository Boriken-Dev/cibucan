//! What the machine has is answered at start, before any conversion; and a worker that is not there, or does not
//! start, is said as that, with why, and never read as a machine that has nothing. The stand-in program is the worker
//! here. What was proved is the process's, so these are a program of their own.

#![cfg(feature = "library")]

mod support;

use std::path::{Path, PathBuf};

use cibucan::Step;
use cibucan::testing::Folder;
use cibucan_ffmpeg::{FfmpegConfig, FfmpegConverter, FfmpegStep};
use cibucan_media::{Abilities, ByteConverter};

fn worker(name: &str, config: &str) -> (Folder, PathBuf) {
    let directory = Folder::new(&format!("said-{name}"));
    let program = directory.join(format!("worker{}", std::env::consts::EXE_SUFFIX));
    support::place(env!("CARGO_BIN_EXE_cibucan-ffmpeg-standin"), &program);
    std::fs::write(directory.join("standin.cfg"), config).expect("its configuration");
    (directory, program)
}

fn config(mode: Option<&str>, worker: &Path) -> FfmpegConfig {
    FfmpegConfig {
        mode: mode.map(str::to_string),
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

#[test]
fn what_the_machine_has_is_answered_at_start_before_any_conversion() {
    cibucan::testing::within(120, || {
        let (_folder, program) = worker("start", "");
        let engine =
            FfmpegConverter::try_from(config(Some("worker"), &program)).expect("a configuration");
        let abilities = engine.abilities().expect("an answer");
        assert_eq!(abilities.why, None);
        assert!(abilities.failed.is_empty(), "{:?}", abilities.failed);
        assert!(!abilities.abilities.is_empty());
        if cibucan_ffmpeg::library::encodes("h264_nvenc") {
            assert!(offers(&abilities, "cuda:0"));
            assert!(engine.devices().contains(&"cuda:0".to_string()));
        }
        let log = program.with_file_name("standin.log");
        let runs = std::fs::read_to_string(log).unwrap_or_default();
        assert!(
            runs.lines().all(|run| run.starts_with("prove")),
            "no conversion ran: {runs}"
        );
    });
}

#[test]
fn a_worker_that_does_not_start_is_said_as_that_and_asked_again() {
    cibucan::testing::within(120, || {
        let (folder, program) = worker("broken", "broken=yes\n");
        let path = program.display().to_string();
        let said = |why: &str| {
            assert!(
                why.contains(&path)
                    && why.contains("does not run")
                    && why.contains("libavcodec.so.61"),
                "{why}"
            );
        };
        let step = FfmpegStep::try_from(config(Some("worker"), &program)).expect("a configuration");
        let abilities = step.converter().abilities().expect("an answer");
        assert!(abilities.abilities.is_empty());
        said(&abilities.why.expect("why"));
        let edges = step.edges().expect("an answer");
        assert!(edges.edges.is_empty(), "{:?}", edges.edges);
        said(&edges.why.expect("why"));
        said(&step.library().found().expect_err("nothing was asked"));

        // Repaired under it, it is asked again: nothing of the failure was kept.
        std::fs::write(folder.join("standin.cfg"), "").expect("its configuration");
        let abilities = step.converter().abilities().expect("an answer");
        assert_eq!(abilities.why, None);
        assert!(!abilities.abilities.is_empty());
        assert!(!step.edges().expect("an answer").edges.is_empty());
        assert!(!step.library().found().expect("found").encoders.is_empty());
    });
}

#[test]
fn a_worker_that_is_not_there_is_said_with_where_it_was_looked_for() {
    cibucan::testing::within(120, || {
        let folder = Folder::new("said-gone");
        let gone = folder.join("no-worker-here");
        let why = format!("the worker's program is not there: {}", gone.display());
        let refused =
            FfmpegConverter::try_from(config(Some("worker"), &gone)).expect_err("no worker");
        assert!(refused.message().contains(&why), "{}", refused.message());
        // Built all the same, and asked what there is.
        for mode in [Some("worker"), None] {
            let abilities = FfmpegConverter::new(config(mode, &gone))
                .abilities()
                .expect("an answer");
            assert_eq!(abilities.why.as_deref(), Some(why.as_str()));
        }
        // The host chose its own process: it converts, and says the worker it named is not there.
        let abilities = FfmpegConverter::new(config(Some("library"), &gone))
            .abilities()
            .expect("an answer");
        assert_eq!(abilities.why, None);
        assert!(!abilities.abilities.is_empty());
        let failed = abilities
            .failed
            .iter()
            .find(|failure| failure.device == "worker")
            .expect("told");
        assert_eq!(
            failed.reason,
            format!("{why}; conversions run in this process")
        );
    });
}
