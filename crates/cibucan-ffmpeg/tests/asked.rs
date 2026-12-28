//! What a conversion asks to be proved: the encoders of its codec, each once, on the device it names, and no other.
//! The stand-in program is the worker here, and its log says what it was asked. What was proved is the process's, so
//! these are a program of their own.

#![cfg(feature = "library")]

mod support;

use core::time::Duration;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use cibucan::testing::Folder;
use cibucan_ffmpeg::{FfmpegConfig, FfmpegConverter};
use cibucan_media::{ByteConverter, Session, Spec};

/// The stand-in as the worker, alone in a directory with its configuration beside it.
fn worker(name: &str, config: &str) -> (Folder, PathBuf) {
    let directory = Folder::new(&format!("asked-{name}"));
    let program = directory.join(format!("worker{}", std::env::consts::EXE_SUFFIX));
    support::place(env!("CARGO_BIN_EXE_cibucan-ffmpeg-standin"), &program);
    std::fs::write(directory.join("standin.cfg"), config).expect("its configuration");
    (directory, program)
}

fn engine(worker: &Path, change: impl FnOnce(&mut FfmpegConfig)) -> FfmpegConverter {
    let mut config = FfmpegConfig {
        mode: Some("worker".to_string()),
        worker: Some(worker.to_string_lossy().into_owned()),
        ..FfmpegConfig::default()
    };
    change(&mut config);
    FfmpegConverter::try_from(config).expect("a configuration")
}

/// The runs of the stand-in, each as its words joined by spaces.
fn runs(program: &Path) -> Vec<String> {
    let log = program.with_file_name("standin.log");
    let text = std::fs::read_to_string(log).unwrap_or_default();
    text.lines().map(|line| line.replace('\t', " ")).collect()
}

/// The proofs it was asked for.
fn asked(program: &Path) -> Vec<String> {
    let runs = runs(program);
    let proofs = runs.iter().filter_map(|run| run.strip_prefix("prove "));
    proofs.map(str::to_string).collect()
}

fn h264() -> Spec {
    Spec {
        from: "video/mp2t; codecs=\"mp4v.61, mp4a.40.2\"".to_string(),
        to: "video/mp2t; codecs=\"avc1\"".to_string(),
        ..Spec::default()
    }
}

fn on(session: &mut dyn Session) -> Option<String> {
    session.info().expect("its info").device
}

#[test]
fn a_conversion_proves_the_encoders_of_its_codec_alone_each_once_and_waits_for_no_other() {
    cibucan::testing::within(180, || {
        // One device's HEVC encoder never answers, and its AV1 encoder says no.
        let (_folder, program) = worker("codec", "silent=hevc_nvenc\nrefuses=av1_nvenc\n");
        let engine = engine(&program, |_| {});
        // Kept off devices, or copying: nothing is proved.
        let processor = Spec {
            device: Some("software".to_string()),
            ..h264()
        };
        drop(engine.open(processor).expect("a session"));
        let copied = Spec {
            to: "video/mp2t".to_string(),
            ..h264()
        };
        drop(engine.open(copied).expect("a session"));
        assert_eq!(asked(&program), Vec::<String>::new());

        // Two that ask at once.
        let began = Instant::now();
        let mut sessions = std::thread::scope(|scope| {
            let two = [(); 2].map(|()| scope.spawn(|| engine.open(h264()).expect("a session")));
            two.map(|opening| opening.join().expect("opened"))
        });
        let took = began.elapsed();
        assert!(took < Duration::from_secs(8), "{took:?}");
        let proofs = asked(&program);
        let encodes = proofs.iter().filter(|proof| proof.starts_with("encodes "));
        assert!(
            encodes
                .clone()
                .all(|proof| proof.starts_with("encodes h264_")),
            "{proofs:?}"
        );
        let once: HashSet<&String> = proofs.iter().collect();
        assert_eq!(once.len(), proofs.len(), "each proved once: {proofs:?}");
        if !cibucan_ffmpeg::library::encodes("h264_nvenc") {
            eprintln!("the libraries here list no `h264_nvenc`: no device to convert on");
            return;
        }
        for session in &mut sessions {
            assert_eq!(on(&mut **session).as_deref(), Some("cuda:0"));
        }

        // Asked what the machine has, everything is proved and takes its time. What refuses while conversions run on
        // its device may have lacked what they hold: it stands while they run, and is asked again once after.
        let count = |name: &str| {
            let wanted = format!("encodes {name} ");
            let proofs = asked(&program);
            proofs
                .iter()
                .filter(|proof| proof.starts_with(&wanted))
                .count()
        };
        assert!(engine.devices().contains(&"cuda:0".to_string()));
        let _ = engine.devices();
        assert_eq!((count("av1_nvenc"), count("hevc_nvenc")), (1, 1));
        drop(sessions);
        let _ = engine.devices();
        let _ = engine.devices();
        assert_eq!((count("av1_nvenc"), count("hevc_nvenc")), (2, 1));
        // Refused with the device free, it is not asked again when the device is in use.
        let busy = engine.open(h264()).expect("a session");
        let _ = engine.devices();
        assert_eq!((count("av1_nvenc"), count("hevc_nvenc")), (2, 1));
        drop(busy);
        assert!(engine.abilities().expect("an answer").failed.is_empty());
    });
}

/// Waits for a run of the stand-in that holds `word`: a session's program writes its words once it runs.
#[cfg(unix)]
fn ran_with(program: &Path, word: &str) -> bool {
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(20) {
        if runs(program)
            .iter()
            .any(|run| run.split(' ').any(|have| have == word))
        {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// A render node is a path, so where there are none there is nothing to name.
#[cfg(unix)]
#[test]
fn a_render_node_that_is_named_is_proved_and_used_and_one_that_is_not_there_is_refused() {
    cibucan::testing::within(120, || {
        if !cibucan_ffmpeg::library::encodes("h264_qsv") {
            eprintln!("the libraries here list no `h264_qsv`: nothing to name a node for");
            return;
        }
        let (folder, program) = worker("node", "");
        // What stands for further graphics devices: the worker is a stand-in, so nothing opens them.
        let node = |name: &str| {
            let node = folder.join(name);
            std::fs::write(&node, "").expect("a file");
            node.display().to_string()
        };
        // Named by the host.
        let first = node("renderD129");
        let id = format!("qsv:{first}");
        let hosts = engine(&program, |config| config.hardware.clone_from(&id));
        assert_eq!(hosts.devices(), core::slice::from_ref(&id));
        let mut session = hosts.open(h264()).expect("a session");
        assert_eq!(on(&mut *session), Some(id));
        assert!(ran_with(&program, &format!("which={first}")));
        let proofs = asked(&program);
        assert!(proofs.contains(&format!("encodes h264_qsv picture {first}")));
        assert!(
            proofs.iter().all(|proof| proof.ends_with(&first)),
            "{proofs:?}"
        );

        // Named by the conversion, under a host that named none.
        let second = node("renderD130");
        let id = format!("qsv:{second}");
        let automatic = engine(&program, |_| {});
        let named = |id: &str| Spec {
            device: Some(id.to_string()),
            ..h264()
        };
        let mut session = automatic.open(named(&id)).expect("a session");
        assert_eq!(on(&mut *session), Some(id));
        assert!(ran_with(&program, &format!("which={second}")));

        // One that is not there is refused saying so, and nothing is asked of it.
        let gone = folder.join("renderD131").display().to_string();
        let id = format!("vaapi:{gone}");
        let refused = automatic.open(named(&id)).expect_err("not there");
        let why = format!("there is no render node `{gone}` here");
        assert!(refused.message().contains(&why), "{}", refused.message());
        let missing = engine(&program, |config| config.hardware.clone_from(&id));
        let mut session = missing.open(h264()).expect("a session");
        assert_eq!(on(&mut *session).as_deref(), Some("software"));
        let failed = missing.abilities().expect("an answer").failed;
        assert!(
            failed.iter().any(|failure| failure.reason == why),
            "{failed:?}"
        );
        assert!(asked(&program).iter().all(|proof| !proof.ends_with(&gone)));
    });
}

/// A node named is the one a device's decoding is proved on, for the input's codec and no other.
#[cfg(unix)]
#[test]
fn the_decoding_of_a_named_node_is_proved_on_it_for_the_inputs_codec_alone() {
    cibucan::testing::within(120, || {
        if !cibucan_ffmpeg::library::encodes("h264_vaapi") {
            eprintln!("the libraries here list no `h264_vaapi`");
            return;
        }
        let (folder, program) = worker("decoding", "");
        let node = folder.join("renderD129");
        std::fs::write(&node, "").expect("a file");
        let node = node.display().to_string();
        let id = format!("vaapi:{node}");
        let engine = engine(&program, |config| config.hardware.clone_from(&id));
        let mut session = engine.open(h264()).expect("a session");
        assert_eq!(on(&mut *session), Some(id));
        assert!(ran_with(&program, "decoder=vaapi"));
        assert!(ran_with(&program, &format!("which={node}")));
        let proofs = asked(&program);
        let decodes: Vec<&String> = proofs
            .iter()
            .filter(|proof| proof.starts_with("decodes "))
            .collect();
        assert_eq!(
            decodes,
            [&format!("decodes vaapi mpeg2video mpeg2video {node}")],
            "{proofs:?}"
        );
    });
}

/// The first node is the one the libraries would open by themselves, or not: a conversion that names it gets it.
#[cfg(unix)]
#[test]
fn a_conversion_that_names_the_first_node_is_proved_and_run_on_it_by_name() {
    cibucan::testing::within(120, || {
        let nodes = ["vaapi".to_string()];
        let dri = Path::new("/dev/dri");
        let Some(node) = cibucan_ffmpeg::render_devices(dri, &nodes)
            .into_iter()
            .next()
        else {
            eprintln!("no render node here");
            return;
        };
        if !cibucan_ffmpeg::library::encodes("h264_vaapi") {
            eprintln!("the libraries here list no `h264_vaapi`");
            return;
        }
        let (_folder, program) = worker("first", "");
        let engine = engine(&program, |_| {});
        let id = format!("vaapi:{}", node.id);
        let named = Spec {
            device: Some(id.clone()),
            ..h264()
        };
        let mut session = engine.open(named).expect("a session");
        assert_eq!(on(&mut *session), Some(id));
        assert!(ran_with(&program, &format!("which={}", node.id)));
        let proofs = asked(&program);
        assert!(
            proofs.iter().all(|proof| proof.ends_with(&node.id)),
            "{proofs:?}"
        );
    });
}

/// The first render node of this machine, chosen by the host: what the libraries cannot encode on it leaves it to the
/// program.
#[cfg(unix)]
#[test]
fn a_chosen_device_the_libraries_cannot_encode_on_is_the_programs() {
    cibucan::testing::within(120, || {
        let nodes = ["vaapi".to_string()];
        let dri = Path::new("/dev/dri");
        let Some(node) = cibucan_ffmpeg::render_devices(dri, &nodes)
            .into_iter()
            .next()
        else {
            eprintln!("no render node here");
            return;
        };
        if !cibucan_ffmpeg::library::encodes("h264_vaapi") {
            eprintln!("the libraries here list no `h264_vaapi`");
            return;
        }
        let (_folder, program) = worker(
            "program",
            "hwaccels=vaapi\nencoders=libx264,aac,h264_vaapi,hevc_vaapi\n\
             refuses=h264_vaapi,hevc_vaapi,av1_vaapi,mpeg2_vaapi\n",
        );
        let id = format!("vaapi:{}", node.id);
        let engine = engine(&program, |config| {
            config.hardware.clone_from(&id);
            config.command = true;
            config.ffmpeg = program.to_string_lossy().into_owned();
        });
        assert_eq!(engine.devices(), core::slice::from_ref(&id));
        let abilities = engine.abilities().expect("an answer");
        let offered =
            |ability: &cibucan_media::Ability| ability.devices.iter().any(|device| device.id == id);
        assert!(
            abilities.abilities.iter().any(offered),
            "{:?}",
            abilities.failed
        );
        let mut session = engine.open(h264()).expect("a session");
        assert_eq!(on(&mut *session), Some(id));
    });
}
