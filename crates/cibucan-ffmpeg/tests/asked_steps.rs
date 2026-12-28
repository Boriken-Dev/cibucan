//! The steps' encoders: FFmpeg's own are offered as the build lists them and proved in the worker by the first chain
//! that names them, once. The stand-in program is the worker here, and its log says what it was asked. What was proved
//! is the process's, so this is a program of its own.

#![cfg(feature = "library")]

mod support;

use std::path::Path;

use cibucan::model::{Described, Limit, Open};
use cibucan::run::Waker;
use cibucan::testing::Folder;
use cibucan::{BYTES, Step};
use cibucan_ffmpeg::{FfmpegConfig, FfmpegStep};

fn asked(program: &Path) -> Vec<String> {
    let log = program.with_file_name("standin.log");
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let proofs = text.lines().filter_map(|line| line.strip_prefix("prove\t"));
    proofs.map(|proof| proof.replace('\t', " ")).collect()
}

#[test]
fn a_chain_proves_the_encoder_it_names_in_the_worker_when_first_run_and_once() {
    cibucan::testing::within(120, || {
        let folder = Folder::new("asked-steps");
        let program = folder.join(format!("worker{}", std::env::consts::EXE_SUFFIX));
        support::place(env!("CARGO_BIN_EXE_cibucan-ffmpeg-standin"), &program);
        std::fs::write(folder.join("standin.cfg"), "refuses=libmp3lame\n").expect("written");
        if !["libx264", "libmp3lame"]
            .iter()
            .all(|name| cibucan_ffmpeg::library::encodes(name))
        {
            eprintln!("the libraries here lack `libx264` or `libmp3lame`");
            return;
        }
        let step = FfmpegStep::new(FfmpegConfig {
            mode: Some("worker".to_string()),
            worker: Some(program.to_string_lossy().into_owned()),
            ..FfmpegConfig::default()
        });
        let offers = |name: &str| {
            let edges = step.edges().expect("edges").edges;
            edges.iter().any(|edge| edge.name == name)
        };
        let own = |name: &str| {
            let wanted = format!("encodes {name} ");
            let proofs = asked(&program);
            proofs
                .iter()
                .filter(|proof| proof.starts_with(&wanted))
                .count()
        };
        // Offered, and none of FFmpeg's own encoders proved to say so.
        assert!(offers("encode.libx264") && offers("encode.libmp3lame"));
        for name in ["libx264", "libmp3lame", "aac"] {
            assert_eq!(own(name), 0, "{name}");
        }

        let chain = |encoder: &str| Open {
            edges: [
                "split",
                "decode",
                "filter.picture",
                encoder,
                "join.video/mp2t",
            ]
            .map(str::to_string)
            .to_vec(),
            inputs: vec![Described::new(BYTES)],
            holds: vec![Vec::<Limit>::new()],
            ..Open::default()
        };
        for _ in 0..2 {
            let waker = Waker::new();
            drop(
                step.open(chain("encode.libx264"), waker.signal())
                    .expect("a run"),
            );
        }
        assert_eq!((own("libx264"), own("libmp3lame"), own("aac")), (1, 0, 0));

        // One that does not work is refused in words, and no edge afterwards.
        let waker = Waker::new();
        let refused = step
            .open(chain("encode.libmp3lame"), waker.signal())
            .expect_err("it refuses");
        assert!(
            refused.message().contains("it refuses"),
            "{}",
            refused.message()
        );
        assert!(!offers("encode.libmp3lame") && offers("encode.libx264"));

        // Asked for everything, FFmpeg's own are proved in the worker like the rest.
        let found = step.library().found().expect("found");
        assert!(found.encoders.iter().any(|proven| proven.name == "aac"));
        assert!(
            !found
                .encoders
                .iter()
                .any(|proven| proven.name == "libmp3lame")
        );
        assert_eq!((own("aac"), own("libx264"), own("libmp3lame")), (1, 1, 1));
    });
}
