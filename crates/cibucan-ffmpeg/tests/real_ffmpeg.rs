//! Conversions on a real FFmpeg, each way there is to run one. Every test is ignored unless asked for: they need
//! `ffmpeg`, and `ffprobe` beside it, named by `CIBUCAN_TEST_FFMPEG`:
//!
//! ```text
//! CIBUCAN_TEST_FFMPEG=/usr/bin/ffmpeg cargo test -p cibucan-ffmpeg --test real_ffmpeg -- --ignored
//! ```
//!
//! Their inputs are made by that FFmpeg with what it has, an LGPL build as well: a test picture and a tone, an
//! interlaced MPEG-2 broadcast with AC-3 5.1, H.264 (with its pictures out of order where the encoder makes them so),
//! and a Matroska file.

use core::time::Duration;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Instant;

use cibucan_ffmpeg::{FfmpegConfig, FfmpegConverter};
use cibucan_kit::segment::{Cutter, FRAME_MS};
use cibucan_media::guatiao::library::Object;
use cibucan_media::limits::{Limits, MAX_FRAME_RATE, MAX_HEIGHT, MAX_RATE_KBPS};
use cibucan_media::testing::drive;
use cibucan_media::testing::suite::{Case, converter};
use cibucan_media::{ByteConverter, Session, Spec, StreamSpec, downmix, readiness};

const TS: &str = "video/mp2t";

/// One test at a time: one counts the processes this one started, and the others start some.
fn alone() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn ffmpeg() -> String {
    std::env::var("CIBUCAN_TEST_FFMPEG").expect("CIBUCAN_TEST_FFMPEG names ffmpeg")
}

fn ffprobe() -> PathBuf {
    let ffmpeg = PathBuf::from(ffmpeg());
    ffmpeg.with_file_name(format!("ffprobe{}", std::env::consts::EXE_SUFFIX))
}

/// The ways there are to run a conversion in this build; `CIBUCAN_TEST_MODES` (a list, by commas) keeps some.
fn modes() -> Vec<&'static str> {
    let mut modes = vec!["command"];
    if cfg!(feature = "library") {
        modes.extend(["worker", "library"]);
    }
    if let Ok(kept) = std::env::var("CIBUCAN_TEST_MODES") {
        modes.retain(|mode| kept.split(',').any(|named| named == *mode));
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

/// The encoder of H.264 the build has, with what makes its pictures out of order where it can.
fn h264() -> Vec<&'static str> {
    let listed = Command::new(ffmpeg())
        .args(["-hide_banner", "-encoders"])
        .output()
        .expect("ffmpeg runs");
    let listed = String::from_utf8_lossy(&listed.stdout);
    let has = |name: &str| listed.split_whitespace().any(|word| word == name);
    if has("libx264") {
        vec!["-c:v", "libx264", "-bf", "2"]
    } else if has("libopenh264") {
        vec![
            "-c:v",
            "libopenh264",
            "-allow_skip_frames",
            "0",
            "-b:v",
            "1M",
        ]
    } else {
        panic!("this FFmpeg encodes no H.264")
    }
}

/// An interlaced MPEG-2 broadcast at 29.97 with AC-3 in 5.1, as a transport stream: its fields are said top first
/// and coded as fields.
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
        "setfield=tff",
        "-c:v",
        "mpeg2video",
        "-flags",
        "+ilme+ildct",
        "-top",
        "1",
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
    let mut arguments = vec!["-f", "lavfi", "-i", &picture, "-f", "lavfi", "-i", &sound];
    arguments.extend(h264());
    arguments.extend(["-g", "50", "-c:a", "aac", "-f", "mpegts"]);
    made(&arguments)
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
        .args(h264())
        .args([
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
    // A packet with side data ends its line with an empty field.
    said.lines()
        .map(|line| line.trim_end_matches(',').to_string())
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

/// The times of the pictures of a transport stream, in 90 kHz ticks, as they are sent.
fn picture_times(stream: &[u8]) -> Vec<u64> {
    probed("packet=pts", "v:0", stream)
        .iter()
        .map(|time| time.parse().expect("a time"))
        .collect()
}

/// Those of its pictures a decoder can begin at.
fn key_times(stream: &[u8]) -> Vec<u64> {
    probed("packet=pts,flags", "v:0", stream)
        .iter()
        .filter_map(|row| {
            let (time, flags) = row.split_once(',')?;
            flags
                .starts_with('K')
                .then(|| time.parse().expect("a time"))
        })
        .collect()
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
    let _alone = alone();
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
    let _alone = alone();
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
    let _alone = alone();
    let file = matroska(20);
    let whole = std::fs::read(&file).expect("the file");
    let from = "video/x-matroska; codecs=\"avc1, mp4a.40.2\"";
    let to = "video/mp2t; codecs=\"avc1, mp4a.40.2\"";
    // Coded each picture as it comes, and with those that follow looked at first.
    let ways = modes()
        .into_iter()
        .flat_map(|mode| [(mode, None), (mode, Some(true))]);
    for (mode, all_there) in ways {
        let engine = engine(mode);
        let kept = |starts_at_ms| StreamSpec {
            keep_clock: Some(true),
            starts_at_ms: Some(starts_at_ms),
            whole: all_there,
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
        // Its first picture is where the item has it, within a frame. The command counts an input from its earliest
        // track, which is sound here: primed ahead of the picture, and as far ahead as pictures are reordered (two at
        // most by these encoders).
        let near = if mode == "command" {
            2 * FRAME_MS
        } else {
            FRAME_MS
        };
        assert!(
            later[0].abs_diff(begins) <= near,
            "{mode}: {later:?} from {begins}"
        );
        // After its first piece, it is cut where the conversion from the start is.
        let after: Vec<u64> = from_the_start
            .iter()
            .copied()
            .filter(|time| *time > later[0])
            .collect();
        assert_eq!(
            later.len() - 1,
            after.len(),
            "{mode}: {later:?} and {from_the_start:?}"
        );
        for (cut, whole) in later[1..].iter().zip(&after) {
            match mode {
                "command" => assert!(
                    cut.abs_diff(*whole) <= near,
                    "{mode}: {later:?} and {after:?}"
                ),
                _ => assert_eq!(cut, whole, "{mode}: {later:?} and {after:?}"),
            }
        }
    }
    let _ = std::fs::remove_file(file);
}

#[test]
#[ignore = "needs ffmpeg and ffprobe, named by CIBUCAN_TEST_FFMPEG"]
fn a_broadcast_on_its_own_clock_is_cut_alike_with_sound_on_either_side_or_absent() {
    let _alone = alone();
    let clocked = |begins| StreamSpec {
        keep_clock: Some(true),
        starts_at_ms: Some(begins),
        ..StreamSpec::default()
    };
    // Sound from 300 ms before the picture, from 300 ms after it, and none; then pictures sent out of the order they
    // are shown in, so that a stream joined has some before its first that nothing can decode.
    for (sound, reordered) in [
        (Some("-0.300"), "0"),
        (Some("0.300"), "0"),
        (None, "0"),
        (Some("-0.300"), "2"),
    ] {
        let mut args = vec!["-f", "lavfi", "-i", "testsrc2=s=320x240:r=30:d=20.4"];
        if let Some(offset) = sound {
            args.extend(["-itsoffset", offset, "-f", "lavfi", "-i", "sine=d=20.4"]);
            args.extend(["-c:a", "mp2"]);
        }
        args.extend([
            "-c:v",
            "mpeg2video",
            "-g",
            "17",
            "-sc_threshold",
            "1000000000",
            "-bf",
            reordered,
            "-mpegts_flags",
            "+pat_pmt_at_frames",
            "-muxdelay",
            "0",
            "-output_ts_offset",
            "50000.400",
            "-f",
            "mpegts",
        ]);
        let input = made(&args);
        let keys: Vec<(u64, usize)> = probed("packet=pts,pos,flags", "v:0", &input)
            .iter()
            .filter_map(|row| {
                let mut fields = row.split(',');
                let pts = fields.next()?.parse::<u64>().ok()?;
                let position = fields.next()?.parse().ok()?;
                fields.next()?.starts_with('K').then_some((pts, position))
            })
            .collect();
        // A third of the way in, with the tables before it.
        let (begins, position) = keys[12];
        let cut = &input[position - 2 * 188..];
        let first = keys[0].0;
        // Reordering sends the first picture a frame ahead of when it is shown.
        assert!(
            first.abs_diff(50_000_400 * 90) <= 3000,
            "{reordered}: {first}"
        );
        for mode in modes() {
            let engine = engine(mode);
            let convert_at = |input: &[u8], starts_at_ms| {
                convert(
                    &engine,
                    spec(
                        "video/mp2t; codecs=\"mp4v.61, mp2\"",
                        "video/mp2t; codecs=\"avc1, mp2\"",
                        Limits::new(),
                        clocked(starts_at_ms),
                    ),
                    input,
                )
            };
            // Told the input's own times, nothing moves; told others, both move alike.
            for item_at in [first, 600_000 * 90] {
                let what =
                    format!("{mode}, sound {sound:?}, bf {reordered}, the first at {item_at}");
                let from_start = convert_at(&input, item_at / 90);
                // By the command an input that is not on the told time is counted from its earliest track, so
                // its picture is late by the 300 ms of sound that leads it.
                if mode == "command" && item_at != first {
                    let late = picture_times(&from_start)[0] - item_at;
                    let most = if sound == Some("-0.300") {
                        33_000
                    } else {
                        6_000
                    };
                    assert!(late <= most, "{what}: {late}");
                    continue;
                }
                let later = item_at + (begins - first);
                let from_later = convert_at(cut, later / 90);
                let (whole, part) = (picture_times(&from_start), picture_times(&from_later));
                assert_eq!(whole[0], item_at, "{what}");
                assert_eq!(part[0], later, "{what}");
                assert!(whole.ends_with(&part), "{what}: {part:?} in {whole:?}");
                let after: Vec<_> = cut_at(&from_start)
                    .into_iter()
                    .filter(|time| *time > later / 90)
                    .collect();
                assert!(!after.is_empty(), "{what}");
                assert_eq!(cut_at(&from_later)[1..], after, "{what}");
            }
        }
    }
    let input = made(&[
        "-f",
        "lavfi",
        "-i",
        "sine=d=6",
        "-c:a",
        "mp2",
        "-output_ts_offset",
        "50000.400",
        "-muxdelay",
        "0",
        "-f",
        "mpegts",
    ]);
    let sound_times = |bytes: &[u8]| -> Vec<u64> {
        probed("packet=pts", "a:0", bytes)
            .iter()
            .map(|time| time.parse().expect("a time"))
            .collect()
    };
    let frames: Vec<(u64, usize)> = probed("packet=pts,pos", "a:0", &input)
        .iter()
        .filter_map(|row| {
            let (pts, position) = row.split_once(',')?;
            Some((pts.parse().ok()?, position.parse().ok()?))
        })
        .collect();
    // The first frame a third of the way in that begins a packet of its own, with the tables before it.
    let (begins, position) = frames
        .windows(2)
        .skip(frames.len() / 3)
        .find(|pair| {
            let position = pair[1].1;
            position != pair[0].1 && input[position] == 0x47 && input[position + 1] & 0x40 != 0
        })
        .map(|pair| pair[1])
        .expect("a place to cut");
    let mut cut = input[..3 * 188].to_vec();
    cut.extend_from_slice(&input[position..]);
    for mode in modes() {
        let engine = engine(mode);
        let convert_at = |input: &[u8], pts: u64| {
            convert(
                &engine,
                spec(TS, TS, Limits::new(), clocked(pts / 90)),
                input,
            )
        };
        let whole = sound_times(&convert_at(&input, frames[0].0));
        let part = sound_times(&convert_at(&cut, begins));
        assert_eq!(whole, sound_times(&input), "{mode}, sound only");
        assert!(whole.ends_with(&part), "{mode}: {part:?} in {whole:?}");
    }
}

#[test]
#[ignore = "needs ffmpeg and ffprobe, named by CIBUCAN_TEST_FFMPEG"]
fn a_picture_of_the_codec_asked_for_is_cut_by_the_clock_where_that_is_asked_each_way() {
    let _alone = alone();
    let codecs = "video/mp2t; codecs=\"avc1, mp2\"";
    // Its own keyframes are 1.6 s apart, and then ten seconds, which is longer than the clock's.
    for apart in ["40", "250"] {
        let input = made(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x240:r=25:d=13",
            "-f",
            "lavfi",
            "-i",
            "sine=d=13",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-bf",
            "0",
            "-g",
            apart,
            "-sc_threshold",
            "0",
            "-c:a",
            "mp2",
            "-output_ts_offset",
            "50000.700",
            "-muxdelay",
            "0",
            "-f",
            "mpegts",
        ]);
        let begins = picture_times(&input)[0] / 90;
        let own = cut_at(&input);
        for mode in modes() {
            let engine = engine(mode);
            for by_word in [None, Some(true)] {
                let asked = StreamSpec {
                    keep_clock: Some(true),
                    starts_at_ms: Some(begins),
                    clock_keyframes: by_word,
                    ..StreamSpec::default()
                };
                let mut limits = Limits::new();
                limits.set("max_height", 120);
                let spec = || spec("video/mp2t", codecs, limits.clone(), asked.clone());
                let what = format!("{mode}, {apart} apart, {by_word:?}");
                let said = engine.open(spec()).expect("a session").info();
                assert_eq!(said.expect("said").clock_keyframes, by_word, "{what}");
                let output = convert(&engine, spec(), &input);
                let cuts = cut_at(&output);
                match by_word {
                    // Where the input's are, which by the command is to a frame.
                    None => {
                        let near = |(cut, own): (&u64, &u64)| cut.abs_diff(*own) <= 40;
                        let alike = cuts.len() == own.len() && cuts.iter().zip(&own).all(near);
                        assert!(alike, "{what}: {cuts:?} and {own:?}");
                    }
                    Some(_) => {
                        assert_eq!(cuts.len(), 7, "{what}: {cuts:?}");
                        for (at, cut) in cuts[1..].iter().enumerate() {
                            let there = 50_002_000 + at as u64 * 2000;
                            let late = cut.checked_sub(there);
                            assert!(late.is_some_and(|ms| ms < 40), "{what}: {cuts:?}");
                        }
                    }
                }
            }
        }
    }
}

#[test]
#[ignore = "needs ffmpeg and ffprobe, named by CIBUCAN_TEST_FFMPEG"]
fn a_jump_of_the_clock_is_closed_on_a_clock_that_is_told_each_way() {
    let _alone = alone();
    let part = |offset| {
        made(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x240:r=25:d=4",
            "-f",
            "lavfi",
            "-i",
            "sine=d=4",
            "-c:v",
            "mpeg2video",
            "-bf",
            "0",
            "-c:a",
            "mp2",
            "-output_ts_offset",
            offset,
            "-muxdelay",
            "0",
            "-f",
            "mpegts",
        ])
    };
    for (first, then) in [("1000", "3000"), ("3000", "1000")] {
        let mut input = part(first);
        input.extend(part(then));
        for mode in modes() {
            let output = convert(
                &engine(mode),
                spec(
                    "video/mp2t; codecs=\"mp4v.61, mp2\"",
                    "video/mp2t; codecs=\"avc1, mp2\"",
                    Limits::new(),
                    StreamSpec {
                        keep_clock: Some(true),
                        starts_at_ms: Some(600_000),
                        ..StreamSpec::default()
                    },
                ),
                &input,
            );
            let what = format!("{mode}, from {first} to {then}");
            let times = picture_times(&output);
            assert!(times.len() > 190, "{what}: {} pictures", times.len());
            // Its sound may lead its first picture by what the encoder of the sound is primed by.
            assert!(
                times[0].abs_diff(600_000 * 90) <= 6_000,
                "{what}: {}",
                times[0]
            );
            let apart = times.windows(2).map(|pair| pair[1] as i64 - pair[0] as i64);
            let (least, most) = (apart.clone().min(), apart.max());
            assert!(
                least > Some(0) && most < Some(45_000),
                "{what}: {least:?} to {most:?}"
            );
        }
    }
}

/// How long after it is opened a session gives its first byte, its input written at the speed it plays at.
fn first_byte(engine: &FfmpegConverter, spec: Spec, input: &[u8], seconds: u32) -> Duration {
    let began = Instant::now();
    let mut session = engine.open(spec).expect("a session");
    let pace = input.len() as f64 / f64::from(seconds);
    let mut written = 0;
    let mut block = vec![0; 64 << 10];
    while began.elapsed() < Duration::from_secs(60) {
        let due = ((began.elapsed().as_secs_f64() * pace) as usize).min(input.len());
        if written < due {
            let taken = session.write(&input[written..due]).expect("taken");
            written += usize::try_from(taken).expect("a count");
        } else if written == input.len() {
            session.end_input().expect("ended");
        }
        session.poll(readiness::READABLE, 5).expect("polled");
        if session.read(&mut block).expect("read") > 0 {
            return began.elapsed();
        }
    }
    panic!("no output in a minute")
}

#[test]
#[ignore = "needs ffmpeg and ffprobe, named by CIBUCAN_TEST_FFMPEG"]
fn a_broadcast_begins_no_later_for_its_head_being_looked_at() {
    let _alone = alone();
    let sound = made(&[
        "-f",
        "lavfi",
        "-i",
        "sine=d=12",
        "-c:a",
        "ac3",
        "-mpegts_flags",
        "+system_b",
        "-f",
        "mpegts",
    ]);
    let pictures = broadcast(12);
    let engine = engine("command");
    for (input, from, to) in [
        (
            &sound,
            "video/mp2t; codecs=ac-3",
            "video/mp2t; codecs=mp4a.40.2",
        ),
        (
            &pictures,
            "video/mp2t; codecs=\"mp4v.61, ac-3\"",
            "video/mp2t; codecs=\"avc1, mp4a.40.2\"",
        ),
    ] {
        // On the clock it is told the head is looked at; counting for itself, the program is started at once.
        let soonest = |told: Option<u64>| {
            let stream = StreamSpec {
                keep_clock: told.map(|_| true),
                starts_at_ms: told,
                ..StreamSpec::default()
            };
            (0..3)
                .map(|_| {
                    let spec = spec(from, to, Limits::new(), stream.clone());
                    first_byte(&engine, spec, input, 12)
                })
                .min()
                .expect("three runs")
        };
        let (counted, told) = (soonest(None), soonest(Some(600_000)));
        println!("{from}: first byte after {counted:?} counted, {told:?} told");
        assert!(
            told <= counted + Duration::from_millis(400),
            "{from}: {told:?} against {counted:?}"
        );
    }
}

#[test]
#[ignore = "needs ffmpeg and ffprobe, named by CIBUCAN_TEST_FFMPEG"]
fn a_source_key_frame_of_a_picture_left_out_goes_to_the_next_each_way() {
    let _alone = alone();
    let input = made(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=320x240:r=30:d=6",
        "-c:v",
        "mpeg2video",
        "-g",
        "17",
        "-sc_threshold",
        "1000000000",
        "-bf",
        "0",
        "-f",
        "mpegts",
    ]);
    let sent = key_times(&input);
    assert_eq!(sent.len(), 11);
    for mode in modes() {
        let output = convert(
            &engine(mode),
            spec(
                "video/mp2t; codecs=mp4v.61",
                "video/mp2t; codecs=mp4v.61",
                Limits::new().with(MAX_FRAME_RATE, 15_000),
                StreamSpec {
                    keep_clock: Some(true),
                    ..StreamSpec::default()
                },
            ),
            &input,
        );
        let pictures = picture_times(&output).len();
        assert!((88..=92).contains(&pictures), "{mode}: {pictures} pictures");
        let got = key_times(&output);
        assert_eq!(got.len(), sent.len(), "{mode}: {got:?} of {sent:?}");
        // At the picture given for its time: half a source's picture before at the earliest, one of the
        // output's after at the latest. FFmpeg carries a key frame itself in the command, as much as two after.
        let late = if mode == "command" { 12_000 } else { 6_000 };
        for (got, sent) in got.iter().zip(&sent) {
            assert!(
                got + 1_500 >= *sent && *got <= sent + late,
                "{mode}: {got} for {sent}"
            );
        }
    }
}

#[test]
#[ignore = "needs ffmpeg and ffprobe, named by CIBUCAN_TEST_FFMPEG"]
fn fields_survive_scaling_when_field_coding_is_requested() {
    let _alone = alone();
    let input = broadcast(2);
    for mode in modes() {
        let engine = engine(mode);
        let mut codecs = vec!["mp4v.61"];
        if h264()[1] == "libx264" {
            codecs.push("avc1");
        }
        for codec in codecs {
            let out = convert(
                &engine,
                spec(
                    "video/mp2t; codecs=\"mp4v.61, ac-3\"",
                    &format!("video/mp2t; codecs=\"{codec}, ac-3\""),
                    Limits::new().with(MAX_HEIGHT, 360),
                    StreamSpec {
                        deinterlace: Some(false),
                        ..StreamSpec::default()
                    },
                ),
                &input,
            );
            let fields = probed("frame=height,interlaced_frame,top_field_first", "v:0", &out);
            assert!(
                fields.iter().any(|row| row.starts_with("360,1,1")),
                "{mode}/{codec}: {fields:?}"
            );
            assert!(
                !fields
                    .iter()
                    .any(|row| row.starts_with("360,0,") || row.starts_with("360,1,0"))
            );
        }
    }
}

#[test]
#[ignore = "needs ffmpeg and ffprobe, named by CIBUCAN_TEST_FFMPEG"]
fn the_engine_detects_an_unknown_picture_or_sound_container() {
    let _alone = alone();
    let picture = reordered(2);
    let audio = made(&["-f", "lavfi", "-i", "sine=d=1", "-f", "wav"]);
    for mode in modes() {
        let engine = engine(mode);
        let output = convert(
            &engine,
            spec(
                "video/*",
                "video/mp4; codecs=\"avc1, mp4a.40.2\"",
                Limits::new(),
                StreamSpec::default(),
            ),
            &picture,
        );
        assert_eq!(
            probed("stream=codec_name", "v:0", &output),
            ["h264"],
            "{mode}"
        );
        let output = convert(
            &engine,
            spec("audio/*", "audio/aac", Limits::new(), StreamSpec::default()),
            &audio,
        );
        assert_eq!(
            probed("stream=codec_name", "a:0", &output),
            ["aac"],
            "{mode}"
        );
        assert!(
            engine
                .open(spec(TS, "video/*", Limits::new(), StreamSpec::default()))
                .is_err()
        );
    }
}

#[test]
#[ignore = "needs ffmpeg and ffprobe, named by CIBUCAN_TEST_FFMPEG"]
fn transport_stream_size_can_be_held_to_the_first_output_picture() {
    let _alone = alone();
    let picture = |source: &str, offset| {
        made(&[
            "-f",
            "lavfi",
            "-i",
            source,
            "-c:v",
            "mpeg2video",
            "-output_ts_offset",
            offset,
            "-muxdelay",
            "0",
            "-f",
            "mpegts",
        ])
    };
    let mut input = picture("testsrc2=s=320x240:r=25:d=2", "0");
    input.extend(picture("testsrc2=s=160x120:r=25:d=2", "2"));
    for mode in modes() {
        for fixed in [false, true] {
            let output = convert(
                &engine(mode),
                spec(
                    "video/mp2t; codecs=mp4v.61",
                    "video/mp2t; codecs=avc1",
                    Limits::new(),
                    StreamSpec {
                        keep_size: fixed.then_some(true),
                        ..StreamSpec::default()
                    },
                ),
                &input,
            );
            let sizes = probed("frame=width,height", "v:0", &output);
            assert!(sizes.len() > 90, "{mode}: {} frames", sizes.len());
            assert!(sizes[0].starts_with("320,240"), "{mode}: {sizes:?}");
            assert_eq!(
                sizes.iter().any(|row| row.starts_with("160,120")),
                !fixed && mode != "command",
                "{mode}"
            );
        }
    }
}

#[test]
#[ignore = "needs ffmpeg and ffprobe, named by CIBUCAN_TEST_FFMPEG"]
fn a_picture_already_h264_is_copied_not_encoded_again_each_way() {
    let _alone = alone();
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
        let sizes = |stream: &[u8]| -> Vec<u64> {
            let said = probed("packet=size", "v:0", stream);
            said.iter().filter_map(|size| size.parse().ok()).collect()
        };
        let (made, had) = (sizes(&output), sizes(&input));
        assert_eq!(made.len(), had.len(), "{mode}");
        // MP4 gives each part of a picture a length of four bytes where the stream had a start code of three or four.
        for (made, had) in made.iter().zip(&had) {
            assert!(made.abs_diff(*had) <= 8, "{mode}: {made} and {had}");
        }
    }
}

/// The processes this one started that are still there.
#[cfg(target_os = "linux")]
fn children() -> Vec<String> {
    let mut found = Vec::new();
    for task in std::fs::read_dir("/proc/self/task").expect("tasks") {
        let path = task.expect("a task").path().join("children");
        let said = std::fs::read_to_string(path).unwrap_or_default();
        found.extend(said.split_whitespace().map(str::to_string));
    }
    found
}

/// The processes this one started that are still there, as the system's own tool lists them.
#[cfg(not(target_os = "linux"))]
fn children() -> Vec<String> {
    let parent = std::process::id().to_string();
    let listed = if cfg!(windows) {
        let filter = format!("ParentProcessId={parent}");
        Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg(format!(
                "Get-CimInstance Win32_Process -Filter '{filter}' | Where-Object ProcessId -ne $PID | ForEach-Object ProcessId"
            ))
            .output()
    } else {
        Command::new("pgrep").args(["-P", &parent]).output()
    }
    .expect("the processes listed");
    String::from_utf8_lossy(&listed.stdout)
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

#[test]
#[ignore = "needs ffmpeg and ffprobe, named by CIBUCAN_TEST_FFMPEG"]
fn a_session_dropped_part_way_leaves_no_process_behind() {
    let _alone = alone();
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
    let _alone = alone();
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

/// A plain MP4 of `seconds` with a keyframe every two seconds, its `moov` first or last, as ffmpeg writes one.
fn plain_mp4(seconds: u32, moov_first: bool) -> Vec<u8> {
    let path = std::env::temp_dir().join(format!(
        "cibucan-real-{}-{moov_first}.mp4",
        std::process::id()
    ));
    let picture = format!("testsrc2=s=640x360:r=25:d={seconds}");
    let sound = format!("sine=d={seconds}");
    let status = Command::new(ffmpeg())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i", &picture, "-f", "lavfi", "-i", &sound])
        .args(h264())
        .args(["-g", "50", "-keyint_min", "50", "-c:a", "aac"])
        .args(if moov_first {
            &["-movflags", "+faststart"][..]
        } else {
            &[][..]
        })
        .arg(&path)
        .status()
        .expect("ffmpeg runs");
    assert!(status.success());
    let bytes = std::fs::read(&path).expect("written");
    let _ = std::fs::remove_file(&path);
    bytes
}

#[test]
#[ignore = "needs ffmpeg and ffprobe, named by CIBUCAN_TEST_FFMPEG"]
fn an_mp4_sliced_from_a_time_is_read_by_ffprobe_from_there_in_step() {
    for moov_first in [true, false] {
        let file = plain_mp4(10, moov_first);
        for at in [0, 5_000, 9_900] {
            let mut slice =
                cibucan_kit::slice::open(std::io::Cursor::new(file.clone()), at).expect("sliced");
            let mut bytes = Vec::new();
            slice.read_to_end(&mut bytes).expect("read");
            let begins = slice.begins_at_ms() as f64 / 1000.0;
            assert!(begins <= at as f64 / 1000.0 + 0.05, "{begins} for {at}");
            let first = |streams: &str| -> f64 {
                probed("frame=pts_time", streams, &bytes)
                    .first()
                    .and_then(|time| time.parse().ok())
                    .unwrap_or(f64::NAN)
            };
            let (picture, sound) = (first("v:0"), first("a:0"));
            assert!(
                (picture - begins).abs() < 0.04,
                "moov first {moov_first}, at {at}: picture at {picture} of {begins}"
            );
            assert!(
                (sound - picture).abs() < 0.05,
                "moov first {moov_first}, at {at}: sound at {sound}, picture at {picture}"
            );
            let pictures = probed("frame=pts_time", "v:0", &bytes).len();
            let expected = ((10.0 - begins) * 25.0).round() as usize;
            assert!(
                pictures.abs_diff(expected) <= 1,
                "{pictures} pictures of {expected}"
            );
        }
    }
}
