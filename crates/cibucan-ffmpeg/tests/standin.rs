//! The provider over the stand-in `ffmpeg`: the contract suite, devices proved and remembered when they fail, a
//! conversion that goes on on the processor when its device fails, bounds per device, and nothing of an item's text
//! on a command line.

mod support;

use core::time::Duration;
use std::path::PathBuf;

use cibucan::testing::Folder;
use cibucan_ffmpeg::{DeviceBound, FfmpegConfig, FfmpegConverter};
use cibucan_media::limits::{Limits, MAX_HEIGHT};
use cibucan_media::testing::drive;
use cibucan_media::testing::suite::{Case, converter};
use cibucan_media::{ByteConverter, Spec, StreamSpec};

/// A directory of its own for `name`, with the stand-in as `ffmpeg` in it and `config` beside it.
fn standin(name: &str, config: &str) -> (Folder, PathBuf) {
    let directory = Folder::new(&format!("standin-{name}"));
    let program = directory.join(format!("ffmpeg{}", std::env::consts::EXE_SUFFIX));
    support::place(env!("CARGO_BIN_EXE_cibucan-ffmpeg-standin"), &program);
    std::fs::write(directory.join("standin.cfg"), config).expect("its configuration");
    (directory, program)
}

/// The command lines the stand-in was run with, each as its words.
fn runs(program: &std::path::Path) -> Vec<Vec<String>> {
    let log = program.with_file_name("standin.log");
    let text = std::fs::read_to_string(log).unwrap_or_default();
    text.lines()
        .map(|line| line.split('\t').map(str::to_string).collect())
        .collect()
}

fn provider(program: &std::path::Path, change: impl FnOnce(&mut FfmpegConfig)) -> FfmpegConverter {
    let mut config = FfmpegConfig {
        ffmpeg: program.to_string_lossy().into_owned(),
        mode: Some("command".to_string()),
        ..FfmpegConfig::default()
    };
    change(&mut config);
    FfmpegConverter::try_from(config).expect("a configuration")
}

fn packet(pid: u16, starts: bool, counter: u8, payload: &[u8]) -> Vec<u8> {
    let mut packet = vec![
        0x47,
        (u8::from(starts) << 6) | (pid >> 8) as u8,
        pid as u8,
        0x10 | (counter & 0x0f),
    ];
    packet.extend_from_slice(payload);
    packet.resize(188, 0xff);
    packet
}

fn section(table: u8, body: &[u8]) -> Vec<u8> {
    let length = 5 + body.len() + 4;
    let mut bytes = vec![0x00, table, 0xb0 | (length >> 8) as u8, length as u8];
    bytes.extend_from_slice(&[0x00, 0x01, 0xc1, 0x00, 0x00]);
    bytes.extend_from_slice(body);
    bytes.extend_from_slice(&[0, 0, 0, 0]);
    bytes
}

/// A transport stream of MPEG-2 video, a picture a second, one a decoder can begin at every two seconds.
fn stream(seconds: u64) -> Vec<u8> {
    let mut bytes = packet(0, true, 0, &section(0x00, &[0x00, 0x01, 0xf0, 0x00]));
    bytes.extend(packet(
        0x1000,
        true,
        0,
        &section(
            0x02,
            &[0xe1, 0x00, 0xf0, 0x00, 0x02, 0xe1, 0x00, 0xf0, 0x00],
        ),
    ));
    for (counter, time) in (0..seconds * 1000).step_by(1000).enumerate() {
        let ticks = time * 90;
        let stamp = [
            0x21 | ((ticks >> 30) as u8 & 0x07) << 1,
            (ticks >> 22) as u8,
            ((ticks >> 15) as u8 & 0x7f) << 1 | 1,
            (ticks >> 7) as u8,
            (ticks as u8 & 0x7f) << 1 | 1,
        ];
        let mut payload = vec![0, 0, 1, 0xe0, 0, 0, 0x80, 0x80, 5];
        payload.extend_from_slice(&stamp);
        payload.extend_from_slice(if time % 2000 == 0 {
            &[0, 0, 1, 0xb3]
        } else {
            &[0, 0, 1, 0x00]
        });
        bytes.extend(packet(0x100, true, counter as u8, &payload));
        bytes.extend(packet(0x100, false, counter as u8, &[7; 32]));
    }
    bytes
}

const BUILD: &str =
    "hwaccels=cuda\nencoders=libx264,aac,h264_nvenc,hevc_nvenc\ndecoders=h264,mpeg2video\n";

/// A broadcast to H.264 at 480 lines: a conversion a device can make.
fn smaller() -> Spec {
    Spec {
        from: "video/mp2t; codecs=\"mp4v.61\"".to_string(),
        to: "video/mp2t; codecs=\"avc1\"".to_string(),
        limits: Limits::new().with(MAX_HEIGHT, 480),
        ..Spec::default()
    }
}

#[test]
fn the_provider_over_the_standin_passes_the_contract_suite() {
    let (_folder, program) = standin("suite", BUILD);
    let engine = provider(&program, |_| {});
    let case = Case {
        spec: Spec {
            from: "video/mp2t; codecs=\"mp4v.61\"".to_string(),
            to: "video/mp2t".to_string(),
            ..Spec::default()
        },
        input: stream(60),
        within: Duration::from_secs(20),
    };
    converter(&engine, &case).assert_ok();
}

#[test]
fn a_device_is_offered_only_once_it_has_proved_itself_and_one_that_fails_says_why() {
    let (_folder, program) = standin("proved", BUILD);
    let abilities = provider(&program, |_| {}).abilities().expect("an answer");
    let converting = abilities
        .abilities
        .iter()
        .find(|ability| !ability.lossless)
        .expect("a conversion");
    let cuda = converting
        .devices
        .iter()
        .find(|device| device.id == "cuda:0")
        .expect("the device");
    assert_eq!(
        (cuda.kind.as_str(), cuda.encodes.clone()),
        ("hardware", vec!["h264".to_string(), "hevc".to_string()])
    );
    // Each proof was a test picture encoded on the device, nothing read.
    let proofs: Vec<Vec<String>> = runs(&program)
        .into_iter()
        .filter(|run| run.contains(&"null".to_string()))
        .collect();
    assert_eq!(proofs.len(), 2);
    assert!(
        proofs[0].join(" ").contains("-init_hw_device cuda=hw:0"),
        "{:?}",
        proofs[0]
    );

    let (_folder, failing) = standin("failing", &format!("{BUILD}fails=cuda\n"));
    let abilities = provider(&failing, |_| {}).abilities().expect("an answer");
    assert!(
        abilities
            .abilities
            .iter()
            .all(|ability| ability.devices.iter().all(|device| device.id == "software"))
    );
    assert_eq!(abilities.failed.len(), 2);
    assert_eq!(
        (
            abilities.failed[0].device.as_str(),
            abilities.failed[0].tried.as_str()
        ),
        ("cuda:0", "encode h264")
    );
    assert!(
        abilities.failed[0]
            .reason
            .contains("Device creation failed"),
        "{:?}",
        abilities.failed[0]
    );
    // Told to stay off devices, none is tried.
    let (_folder, off) = standin("off", BUILD);
    let abilities = provider(&off, |config| config.hardware = "off".to_string())
        .abilities()
        .expect("an answer");
    assert!(abilities.failed.is_empty());
    assert!(
        runs(&off)
            .iter()
            .all(|run| !run.contains(&"-init_hw_device".to_string()))
    );
}

#[test]
fn a_device_that_fails_part_way_is_replaced_by_the_processor_and_not_offered_again() {
    // The device stops before a second place to cut was reached: what was written is given to the processor again.
    let (_folder, program) = standin("fails", &format!("{BUILD}breaks_after=1000\n"));
    let engine = provider(&program, |_| {});
    let input = stream(30);
    let mut session = engine.open(smaller()).expect("a session");
    let output = drive(&mut *session, &input, Duration::from_secs(20)).expect("converted");
    assert_eq!(output, input);
    assert_eq!(
        session.info().expect("its info").device.as_deref(),
        Some("software")
    );
    let lines: Vec<String> = runs(&program).iter().map(|run| run.join(" ")).collect();
    let conversions: Vec<&String> = lines
        .iter()
        .filter(|line| line.contains("pipe:0"))
        .collect();
    assert_eq!(conversions.len(), 2, "{lines:#?}");
    assert!(
        conversions[0].contains("-c:v h264_nvenc"),
        "{}",
        conversions[0]
    );
    assert!(
        conversions[1].contains("-c:v libx264") && !conversions[1].contains("cuda"),
        "{}",
        conversions[1]
    );
    let abilities = engine.abilities().expect("an answer");
    assert!(
        abilities
            .failed
            .iter()
            .any(|failure| failure.device == "cuda:0" && failure.tried == "convert")
    );
    assert!(
        abilities
            .abilities
            .iter()
            .all(|ability| ability.devices.iter().all(|device| device.id != "cuda:0"))
    );
}

#[test]
fn a_device_at_its_bound_sends_the_next_conversion_to_the_processor() {
    let (_folder, program) = standin("bound", BUILD);
    let engine = provider(&program, |config| {
        config.devices = vec![DeviceBound {
            device: "cuda:0".to_string(),
            at_once: Some(1),
        }];
    });
    let mut first = engine.open(smaller()).expect("a session");
    let mut second = engine.open(smaller()).expect("a session");
    assert_eq!(
        first.info().expect("its info").device.as_deref(),
        Some("cuda:0")
    );
    assert_eq!(
        second.info().expect("its info").device.as_deref(),
        Some("software")
    );
    // Asked for the processor, it is the processor's, and a device not here is refused by its id.
    let asked = Spec {
        device: Some("software".to_string()),
        ..smaller()
    };
    let mut third = engine.open(asked).expect("a session");
    assert_eq!(
        third.info().expect("its info").device.as_deref(),
        Some("software")
    );
    let elsewhere = Spec {
        device: Some("cuda:7".to_string()),
        ..smaller()
    };
    let refused = engine.open(elsewhere).expect_err("no such device");
    assert!(
        refused.message().contains("`cuda:7`"),
        "{}",
        refused.message()
    );
    for session in [&mut first, &mut second, &mut third] {
        session.close().expect("closed");
    }
}

#[test]
fn nothing_of_an_items_text_reaches_a_command_line() {
    let (_folder, program) = standin("words", BUILD);
    let engine = provider(&program, |config| config.hardware = "off".to_string());
    let spec = Spec {
        from: "video/mp2t; codecs=\"mp4v.61\"; title=\"Late Show; rm -rf /\"".to_string(),
        stream: Some(StreamSpec {
            starts_at_ms: Some(600_000),
            keep_clock: Some(true),
            ..StreamSpec::default()
        }),
        ..smaller()
    };
    let mut session = engine.open(spec).expect("a session");
    drive(&mut *session, &stream(4), Duration::from_secs(20)).expect("converted");
    let conversion = runs(&program)
        .into_iter()
        .find(|run| run.contains(&"pipe:0".to_string()))
        .expect("run");
    assert!(
        conversion
            .iter()
            .all(|word| !word.contains("Late Show") && !word.contains("rm -rf")),
        "{conversion:?}"
    );
    // Each word is one argument: no word holds a space a shell would split on.
    assert!(
        conversion.iter().all(|word| !word.contains(' ')),
        "{conversion:?}"
    );
    // Its first picture, at zero on the stream's clock, is not on the told time: the input's times are not kept.
    assert!(!conversion.join(" ").contains("-copyts"), "{conversion:?}");
    assert!(
        conversion.join(" ").contains("-output_ts_offset 600.000"),
        "{conversion:?}"
    );
}

#[test]
fn a_program_that_does_not_answer_is_ended_within_its_time_and_says_what_was_asked() {
    cibucan::testing::within(120, || {
        std::thread::scope(|scope| {
            // A question it is asked of itself.
            scope.spawn(|| {
                let (_folder, program) =
                    standin("hangs-asked", &format!("{BUILD}hangs=-encoders\n"));
                let abilities = provider(&program, |_| {}).abilities().expect("an answer");
                let why = abilities.why.expect("why");
                assert!(why.contains("-hide_banner -encoders` did not end"), "{why}");
            });
            // A trial of a device.
            scope.spawn(|| {
                let (_folder, program) =
                    standin("hangs-tried", &format!("{BUILD}hangs=h264_nvenc\n"));
                let abilities = provider(&program, |_| {}).abilities().expect("an answer");
                let failed = &abilities.failed[0];
                assert_eq!(failed.tried, "encode h264");
                assert!(
                    failed.reason.contains("-c:v h264_nvenc")
                        && failed.reason.contains("did not end"),
                    "{}",
                    failed.reason
                );
            });
        });
    });
}
