//! The program run as a person runs it: copied into a folder of its own with two plugin libraries beside it, which
//! know a form nothing else knows. It lists them, finds the ways, converts, refuses to write over a file and says
//! when there is no way, each with its exit code and words.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The library cargo built for `stem`, the newest under the profile folder.
fn library(stem: &str) -> PathBuf {
    let file = format!(
        "{}{stem}{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    let program = PathBuf::from(env!("CARGO_BIN_EXE_cibucan"));
    let profile = program
        .ancestors()
        .skip(1)
        .find(|dir| dir.join("build").is_dir() || dir.join("deps").is_dir())
        .expect("the profile folder")
        .to_path_buf();
    let mut found = Vec::new();
    let mut folders = vec![profile];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => folders.push(entry.path()),
                Ok(_) if entry.file_name() == file.as_str() => found.push(entry.path()),
                _ => {}
            }
        }
    }
    found.sort_by_key(|path| {
        core::cmp::Reverse(path.metadata().and_then(|meta| meta.modified()).ok())
    });
    found
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("{file} is not built"))
}

/// A folder of its own holding the program, and the plugin libraries of `stems` beside it.
fn installed(name: &str, stems: &[&str]) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("cibucan-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).expect("a folder");
    let program = PathBuf::from(env!("CARGO_BIN_EXE_cibucan"));
    std::fs::copy(&program, folder.join(program.file_name().expect("a name"))).expect("copied");
    for stem in stems {
        let path = library(stem);
        std::fs::copy(&path, folder.join(path.file_name().expect("a name"))).expect("copied");
    }
    folder
}

fn run(folder: &Path, arguments: &[&str]) -> (i32, String, String) {
    let program = folder.join(
        PathBuf::from(env!("CARGO_BIN_EXE_cibucan"))
            .file_name()
            .expect("a name"),
    );
    let Output {
        status,
        stdout,
        stderr,
    } = Command::new(program)
        .args(arguments)
        .current_dir(folder)
        .output()
        .expect("it runs");
    (
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

#[test]
fn the_program_converts_through_the_plugins_beside_it_and_says_what_it_cannot_do() {
    let folder = installed(
        "plugins",
        &["cibucan_test_flonk_maker", "cibucan_test_flonk_reader"],
    );

    let (code, said, _) = run(&folder, &["engines"]);
    assert_eq!(code, 0);
    assert!(
        said.contains("test_flonk_maker") && said.contains("test_flonk_reader"),
        "{said}"
    );

    std::fs::write(folder.join("in.dat"), b"hello flonk wibble").expect("written");
    let (code, said, why) = run(&folder, &["ways", "in.dat", "--input-type", "plain"]);
    assert_eq!(code, 0, "{why}");
    assert!(
        said.contains("unflonked: test_flonk_maker: make, then test_flonk_reader: read"),
        "{said}"
    );

    let convert = [
        "convert",
        "in.dat",
        "out.dat",
        "--input-type",
        "plain",
        "--to",
        "unflonked",
    ];
    let (code, _, why) = run(&folder, &convert);
    assert_eq!(code, 0, "{why}");
    assert_eq!(
        std::fs::read(folder.join("out.dat")).expect("made"),
        b"hello flonk wibble"
    );
    // Nothing is left under another name.
    let left: Vec<String> = std::fs::read_dir(&folder)
        .expect("listed")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".part"))
        .collect();
    assert!(left.is_empty(), "{left:?}");

    // Not written over without --force; written over with it.
    std::fs::write(folder.join("out.dat"), b"kept").expect("written");
    let (code, _, why) = run(&folder, &convert);
    assert_eq!(code, 4, "{why}");
    assert!(why.contains("--force"), "{why}");
    assert_eq!(
        std::fs::read(folder.join("out.dat")).expect("kept"),
        b"kept"
    );
    let mut forced = convert.to_vec();
    forced.push("--force");
    let (code, _, why) = run(&folder, &forced);
    assert_eq!(code, 0, "{why}");
    assert_eq!(
        std::fs::read(folder.join("out.dat")).expect("made"),
        b"hello flonk wibble"
    );

    // No way, and what is not understood, in words.
    let (code, _, why) = run(
        &folder,
        &[
            "convert",
            "in.dat",
            "other.dat",
            "--input-type",
            "plain",
            "--to",
            "nothing",
        ],
    );
    assert_eq!(code, 3, "{why}");
    assert!(why.contains("no way from plain to nothing"), "{why}");
    let (code, _, why) = run(
        &folder,
        &[
            "convert",
            "in.dat",
            "other.dat",
            "--input-type",
            "plain",
            "--to",
            "unflonked",
            "--limit",
            "tall",
        ],
    );
    assert_eq!(code, 2, "{why}");
    assert!(why.contains("NAME=VALUE"), "{why}");
    let (code, _, why) = run(
        &folder,
        &["convert", "missing.dat", "other.dat", "--to", "unflonked"],
    );
    assert_eq!(code, 2, "{why}");
    assert!(why.contains("is not a file"), "{why}");
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
#[cfg(not(feature = "ffmpeg"))]
fn without_engines_the_program_says_so() {
    let folder = installed("alone", &[]);
    let (code, _, why) = run(&folder, &["engines"]);
    assert_eq!(code, 3);
    assert!(why.contains("no engine is loaded"), "{why}");
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
#[cfg(feature = "ffmpeg")]
fn with_the_feature_ffmpeg_its_engine_is_built_in() {
    let folder = installed("built-in", &[]);
    let (code, said, why) = run(&folder, &["engines"]);
    assert_eq!(code, 0, "{why}");
    assert!(said.contains("cibucan_ffmpeg (built in)"), "{said}");
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
#[cfg(feature = "ffmpeg")]
fn an_mp4_is_converted_whether_its_moov_comes_first_or_last() {
    use cibucan_ffmpeg::steps::Library;
    use cibucan_ffmpeg::steps::sample::{self, Sample};
    let folder = installed("mp4", &[]);
    let library = Library::proving(None, cibucan_ffmpeg::steps::DEADLINE);
    // More than the libraries keep while they look at a stream's head, which a small file fits in whole.
    let made = sample::make(
        &library,
        &Sample {
            pictures: 750,
            busy: true,
            bit_rate: Some(5_000_000),
            ..Sample::new("video/x-matroska", 640, 360)
        },
    )
    .expect("made");
    assert!(made.len() > 12 << 20, "{} bytes", made.len());
    for moov_first in [true, false] {
        let name = if moov_first { "first" } else { "last" };
        let file = sample::plain_mp4(&made, moov_first).expect("written as MP4");
        std::fs::write(folder.join(format!("{name}.mp4")), file).expect("written");
        let (code, _, why) = run(
            &folder,
            &[
                "convert",
                &format!("{name}.mp4"),
                &format!("{name}.ts"),
                "--to",
                "video/mp2t",
            ],
        );
        assert_eq!(code, 0, "moov {name}: {why}");
        let out = std::fs::read(folder.join(format!("{name}.ts"))).expect("made");
        let tracks = sample::probe(&out).expect("read back");
        let pictures = tracks
            .iter()
            .find(|track| track.medium == "picture")
            .expect("a picture track");
        assert_eq!(pictures.count, 750, "moov {name}");
    }
    let _ = std::fs::remove_dir_all(&folder);
}
