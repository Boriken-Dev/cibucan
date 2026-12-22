//! Conversions on a real FFmpeg, each way there is to run one. Every test is ignored unless asked for: they need
//! `ffmpeg`, and `ffprobe` beside it, named by `CIBUCAN_TEST_FFMPEG`:
//!
//! ```text
//! CIBUCAN_TEST_FFMPEG=/usr/bin/ffmpeg cargo test -p cibucan-ffmpeg --test real_ffmpeg -- --ignored
//! ```
//!
//! Their inputs are made by that FFmpeg: a test picture and a tone, an interlaced MPEG-2 broadcast with AC-3 5.1,
//! H.264 whose decoding times are not its presentation times, and a Matroska file.

use core::time::Duration;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Instant;

use cibucan_ffmpeg::{FfmpegConfig, FfmpegConverter};
use cibucan_kit::segment::{Cutter, FRAME_MS};
use cibucan_media::guatiao::library::Object;
use cibucan_media::limits::{Limits, MAX_HEIGHT, MAX_RATE_KBPS};
use cibucan_media::testing::drive;
use cibucan_media::testing::suite::{Case, converter};
use cibucan_media::{ByteConverter, Session, Spec, StreamSpec, downmix, readiness};

const TS: &str = "video/mp2t";

fn ffmpeg() -> String {
    std::env::var("CIBUCAN_TEST_FFMPEG").expect("CIBUCAN_TEST_FFMPEG names ffmpeg")
}

fn ffprobe() -> PathBuf {
    let ffmpeg = PathBuf::from(ffmpeg());
    ffmpeg.with_file_name(format!("ffprobe{}", std::env::consts::EXE_SUFFIX))
}

/// The ways there are to run a conversion in this build.
fn modes() -> Vec<&'static str> {
    let mut modes = vec!["command"];
    if cfg!(feature = "library") {
        modes.push("worker");
    }
    if cfg!(all(feature = "library", unix)) {
        modes.push("library");
    }
    modes
}

/// An engine that runs conversions as `mode` says, on the processor.
fn engine(mode: &str) -> FfmpegConverter {
    #[cfg(feature = "library")]
    let worker = Some(env!("CARGO_BIN_EXE_cibucan-ffmpeg-worker").to_string());
    #[cfg(not(feature = "library"))]
    let worker = None;
    let engine = FfmpegConverter::try_from(FfmpegConfig {
        ffmpeg: ffmpeg(),
        mode: Some(mode.to_string()),
        worker: worker.filter(|_| mode == "worker"),
        hardware: "off".to_string(),
        ..FfmpegConfig::default()
    })
    .expect("a mode this build has");
    assert_eq!(engine.mode(), mode);
    engine
}

/// What FFmpeg makes of `arguments`, written to its standard output.
fn made(arguments: &[&str]) -> Vec<u8> {
    let output = Command::new(ffmpeg())
        .args(["-hide_banner", "-loglevel", "error"])
        .args(arguments)
        .arg("pipe:1")
        .stdin(Stdio::null())
        .output()
        .expect("ffmpeg runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

/// An interlaced MPEG-2 broadcast at 29.97 with AC-3 in 5.1, as a transport stream.
fn broadcast(seconds: u32) -> Vec<u8> {
    let picture = format!("testsrc=s=720x480:r=30000/1001:d={seconds}");
    let sound = format!("sine=f=440:d={seconds}");
    made(&[
        "-f",
        "lavfi",
        "-i",
        &picture,
        "-f",
        "lavfi",
        "-i",
        &sound,
        "-vf",
        "interlace=scan=tff",
        "-c:v",
        "mpeg2video",
        "-flags",
        "+ilme+ildct",
        "-b:v",
        "4M",
        "-af",
        "pan=5.1|c0=c0|c1=c0|c2=c0|c3=c0|c4=c0|c5=c0",
        "-c:a",
        "ac3",
        "-f",
        "mpegts",
    ])
}

/// H.264 with pictures out of order, so decoding times are not presentation times, and AAC.
fn reordered(seconds: u32) -> Vec<u8> {
    let picture = format!("testsrc2=s=640x360:r=25:d={seconds}");
    let sound = format!("sine=d={seconds}");
    made(&[
        "-f", "lavfi", "-i", &picture, "-f", "lavfi", "-i", &sound, "-c:v", "libx264", "-bf", "2",
        "-g", "50", "-c:a", "aac", "-f", "mpegts",
    ])
}

/// A Matroska file with a keyframe a second, written where it can have cues.
fn matroska(seconds: u32) -> PathBuf {
    let path = std::env::temp_dir().join(format!("cibucan-real-{}.mkv", std::process::id()));
    let picture = format!("testsrc2=s=640x360:r=25:d={seconds}");
    let sound = format!("sine=d={seconds}");
    let status = Command::new(ffmpeg())
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            &picture,
            "-f",
            "lavfi",
            "-i",
            &sound,
        ])
        .args([
            "-c:v",
            "libx264",
            "-g",
            "25",
            "-keyint_min",
            "25",
            "-c:a",
            "aac",
            "-f",
            "matroska",
        ])
        .arg(&path)
        .status()
        .expect("ffmpeg runs");
    assert!(status.success());
    path
}

/// What ffprobe says of `stream`: one line per entry, as CSV.
fn probed(entries: &str, streams: &str, stream: &[u8]) -> Vec<String> {
    let mut child = Command::new(ffprobe())
        .args([
            "-v",
            "error",
            "-select_streams",
            streams,
            "-show_entries",
            entries,
            "-of",
            "csv=p=0",
            "-i",
            "pipe:0",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("ffprobe runs");
    let mut input = child.stdin.take().expect("its input");
    let bytes = stream.to_vec();
    let writer = std::thread::spawn(move || {
        // ffprobe may stop reading once it has seen enough.
        let _ = input.write_all(&bytes);
    });
    let mut said = String::new();
    child
        .stdout
        .take()
        .expect("its output")
        .read_to_string(&mut said)
        .expect("read");
    child.wait().expect("ended");
    writer.join().expect("written");
    said.lines()
        .map(str::to_string)
        .filter(|line| !line.is_empty())
        .collect()
}

fn spec(from: &str, to: &str, limits: Limits, stream: StreamSpec) -> Spec {
    Spec {
        from: from.to_string(),
        to: to.to_string(),
        limits,
        stream: Some(stream),
        ..Spec::default()
    }
}

fn convert(engine: &FfmpegConverter, spec: Spec, input: &[u8]) -> Vec<u8> {
    let mut session = engine.open(spec).expect("a session");
    drive(&mut *session, input, Duration::from_secs(60)).expect("converted")
}

/// The times of the pieces a transport stream is cut into on the two-second clock.
fn cut_at(stream: &[u8]) -> Vec<u64> {
    let mut cutter = Cutter::for_format(TS).expect("a transport stream is cut");
    let mut times: Vec<u64> = cutter
        .push(stream)
        .iter()
        .map(|segment| segment.time_ms)
        .collect();
    times.extend(cutter.finish().map(|segment| segment.time_ms));
    times
}

#[test]
#[ignore = "needs ffmpeg and ffprobe, named by CIBUCAN_TEST_FFMPEG"]
fn the_engine_on_ffmpeg_passes_the_contract_suite_each_way() {
    for mode in modes() {
        let case = Case {
            spec: spec(
                TS,
                "video/mp2t; codecs=\"avc1, mp4a.40.2\"",
                Limits::new().with(MAX_HEIGHT, 240),
                StreamSpec::default(),
            ),
            input: reordered(4),
            within: Duration::from_secs(60),
        };
        converter(&engine(mode), &case).assert_ok();
    }
}

#[test]
#[ignore = "needs ffmpeg and ffprobe, named by CIBUCAN_TEST_FFMPEG"]
fn a_broadcast_comes_out_as_avc1_and_aac_and_its_first_bytes_within_seconds_each_way() {
    let input = broadcast(8);
    for mode in modes() {
        let engine = engine(mode);
        let limits = Limits::new()
            .with(MAX_HEIGHT, 360)
            .with(MAX_RATE_KBPS, 1500);
        let stream = StreamSpec {
            downmix: Some(downmix::STEREO.to_string()),
            ..StreamSpec::default()
        };
        let asked = spec(
            "video/mp2t; codecs=\"mp4v.61, ac-3\"",
            "video/mp4; codecs=\"avc1, mp4a.40.2\"",
            limits,
            stream,
        );
        let mut session = engine.open(asked).expect("a session");
        let began = Instant::now();
        let mut written = 0;
        let mut first = None;
        let mut buffer = vec![0u8; 64 * 1024];
        while first.is_none() && began.elapsed() < Duration::from_secs(10) {
            let ready = session
                .poll(readiness::READABLE | readiness::WRITABLE, 50)
                .expect("polled");
            if ready & readiness::WRITABLE != 0 && written < input.len() {
                written += session.write(&input[written..]).expect("written") as usize;
            }
            if ready & readiness::READABLE != 0 && session.read(&mut buffer).expect("read") > 0 {
                first = Some(began.elapsed());
            }
        }
        let first = first.expect("output within ten seconds");
        assert!(
            first < Duration::from_secs(5),
            "{mode}: the first byte after {first:?}"
        );
        drop(session);

        let output = convert(
            &engine,
            spec(
                "video/mp2t; codecs=\"mp4v.61, ac-3\"",
                "video/mp4; codecs=\"avc1, mp4a.40.2\"",
                Limits::new().with(MAX_HEIGHT, 360),
                StreamSpec {
                    downmix: Some(downmix::STEREO.to_string()),
                    ..StreamSpec::default()
                },
            ),
            &input,
        );
        let codecs = probed("stream=codec_name,codec_tag_string", "v:0", &output);
        assert_eq!(codecs, ["h264,avc1"], "{mode}");
        let sound = probed("stream=codec_name,channels", "a:0", &output);
        assert_eq!(sound, ["aac,2"], "{mode}");
        let shape = probed("stream=height,pix_fmt,field_order", "v:0", &output);
        assert_eq!(shape, ["360,yuv420p,progressive"], "{mode}");
    }
}

#[test]
#[ignore = "needs ffmpeg and ffprobe, named by CIBUCAN_TEST_FFMPEG"]
fn a_conversion_begun_at_a_time_is_stamped_there_and_cut_like_one_begun_at_the_start_each_way() {
    let file = matroska(20);
    let whole = std::fs::read(&file).expect("the file");
    let from = "video/x-matroska; codecs=\"avc1, mp4a.40.2\"";
    let to = "video/mp2t; codecs=\"avc1, mp4a.40.2\"";
    for mode in modes() {
        let engine = engine(mode);
        let kept = |starts_at_ms| StreamSpec {
            keep_clock: Some(true),
            starts_at_ms: Some(starts_at_ms),
            ..StreamSpec::default()
        };
        let limits = Limits::new().with(MAX_HEIGHT, 240);
        let from_the_start = cut_at(&convert(
            &engine,
            spec(from, to, limits.clone(), kept(0)),
            &whole,
        ));
        let mut slice = cibucan_kit::slice::open(std::fs::File::open(&file).expect("open"), 7_300)
            .expect("sliced");
        let begins = slice.begins_at_ms();
        assert!(begins <= 7_300 && begins + 1_000 >= 7_300, "{begins}");
        let mut cut = Vec::new();
        slice.read_to_end(&mut cut).expect("read");
        let later = cut_at(&convert(
            &engine,
            spec(from, to, limits, kept(begins)),
            &cut,
        ));
        // Its first picture is where the item has it, within a frame.
        assert!(
            later[0].abs_diff(begins) <= FRAME_MS,
            "{mode}: {later:?} from {begins}"
        );
        // After its first piece, it is cut where the conversion from the start is.
        let after: Vec<u64> = from_the_start
            .iter()
            .copied()
            .filter(|time| *time > later[0])
            .collect();
        assert_eq!(&later[1..], &after[..], "{mode}");
    }
    let _ = std::fs::remove_file(file);
}

#[test]
#[ignore = "needs ffmpeg and ffprobe, named by CIBUCAN_TEST_FFMPEG"]
fn a_picture_already_h264_is_copied_not_encoded_again_each_way() {
    let input = reordered(6);
    for mode in modes() {
        let output = convert(
            &engine(mode),
            spec(
                "video/mp2t; codecs=\"avc1, mp4a.40.2\"",
                "video/mp4; codecs=\"avc1, mp4a.40.2\"",
                Limits::new(),
                StreamSpec::default(),
            ),
            &input,
        );
        let sizes = |stream: &[u8]| probed("packet=size", "v:0", stream);
        assert_eq!(sizes(&output), sizes(&input), "{mode}");
    }
}

/// The processes this one started that are still there.
fn children() -> Vec<String> {
    let mut found = Vec::new();
    for task in std::fs::read_dir("/proc/self/task").expect("tasks") {
        let path = task.expect("a task").path().join("children");
        let said = std::fs::read_to_string(path).unwrap_or_default();
        found.extend(said.split_whitespace().map(str::to_string));
    }
    found
}

#[test]
#[ignore = "needs ffmpeg and ffprobe, named by CIBUCAN_TEST_FFMPEG"]
fn a_session_dropped_part_way_leaves_no_process_behind() {
    let input = broadcast(4);
    for mode in modes().into_iter().filter(|mode| *mode != "library") {
        let engine = engine(mode);
        let before = children();
        let mut session: Object<dyn Session> = engine
            .open(spec(
                TS,
                "video/mp2t; codecs=\"avc1\"",
                Limits::new().with(MAX_HEIGHT, 240),
                StreamSpec::default(),
            ))
            .expect("a session");
        session.write(&input[..input.len() / 2]).expect("written");
        assert!(
            children().len() > before.len(),
            "{mode}: a process was started"
        );
        drop(session);
        let deadline = Instant::now() + Duration::from_secs(5);
        while children().len() > before.len() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(children(), before, "{mode}");
        assert_eq!(engine.running(), 0, "{mode}");
    }
}

#[test]
#[ignore = "needs ffmpeg and ffprobe, named by CIBUCAN_TEST_FFMPEG"]
fn a_session_nobody_reads_stops_taking_input() {
    let input = broadcast(60);
    for mode in modes() {
        let engine = engine(mode);
        let mut session = engine
            .open(spec(
                TS,
                "video/mp2t; codecs=\"avc1\"",
                Limits::new().with(MAX_HEIGHT, 240),
                StreamSpec::default(),
            ))
            .expect("a session");
        let mut written = 0;
        let mut idle = 0;
        while idle < 40 && written < input.len() {
            let ready = session.poll(readiness::WRITABLE, 50).expect("polled");
            if ready & readiness::WRITABLE == 0 {
                idle += 1;
                continue;
            }
            idle = 0;
            written += session.write(&input[written..]).expect("written") as usize;
        }
        assert!(
            written < input.len(),
            "{mode}: all {written} bytes were taken with nothing read"
        );
    }
}
