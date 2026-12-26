//! Segments known before anything is converted: a conversion begun at any of them gives the same segments as one begun
//! at 0, whether its pictures are handed on (cut where the file can be begun) or encoded (cut on the two-second clock).

#![cfg(feature = "library")]

use core::time::Duration;
use std::io::{Cursor, Read};
use std::path::PathBuf;
use std::sync::OnceLock;

use cibucan_ffmpeg::steps::Library;
use cibucan_ffmpeg::steps::sample::{self, Probed, Sample};
use cibucan_ffmpeg::{FfmpegConfig, FfmpegConverter};
use cibucan_kit::segment::{segments_at, segments_of};
use cibucan_kit::{Cutter, Segment, slice};
use cibucan_media::testing::drive;
use cibucan_media::{ByteConverter, Spec, StreamSpec};

const STREAM: &str = "video/mp2t; codecs=\"avc1, mp4a.40.2\"";

fn made(sample: &Sample) -> Vec<u8> {
    let library = Library::with_worker(Some(PathBuf::from(env!(
        "CARGO_BIN_EXE_cibucan-ffmpeg-worker"
    ))));
    sample::make(&library, sample).expect("made")
}

/// One engine for every conversion here: what it has is found once.
fn engine() -> &'static FfmpegConverter {
    static ENGINE: OnceLock<FfmpegConverter> = OnceLock::new();
    ENGINE.get_or_init(|| {
        FfmpegConverter::try_from(FfmpegConfig {
            mode: Some("library".to_string()),
            hardware: "off".to_string(),
            ..FfmpegConfig::default()
        })
        .expect("a configuration")
    })
}

/// `file`, written as `from`, converted to `to` from `at_ms` on and cut at `times`, or on the clock.
fn converted(
    file: &[u8],
    (from, to): (&str, &str),
    at_ms: u64,
    times: Option<&[u64]>,
) -> Vec<Segment> {
    let mut slice = slice::open(Cursor::new(file), at_ms).expect("sliced");
    let mut input = Vec::new();
    slice.read_to_end(&mut input).expect("read");
    let spec = Spec {
        from: from.to_string(),
        to: to.to_string(),
        stream: Some(StreamSpec {
            keep_clock: Some(true),
            // Pictures handed on keep the file's own times; those encoded are put on the clock from here.
            starts_at_ms: times.is_none().then(|| slice.begins_at_ms()),
            ..StreamSpec::default()
        }),
        ..Spec::default()
    };
    let mut session = engine().open(spec).expect("a session");
    let output = drive(&mut *session, &input, Duration::from_secs(120)).expect("converted");
    let cutter = Cutter::for_format("video/mp2t").expect("cut");
    let mut cutter = match times {
        Some(times) => cutter.cutting_at(times.to_vec()),
        None => cutter,
    };
    let mut segments = cutter.push(&output);
    segments.extend(cutter.finish());
    segments
}

fn track(segments: &[&Segment], medium: &str) -> Probed {
    let bytes: Vec<u8> = segments
        .iter()
        .flat_map(|segment| segment.bytes.clone())
        .collect();
    sample::probe(&bytes)
        .expect("the segments read back")
        .into_iter()
        .find(|track| track.medium == medium)
        .expect("the track")
}

/// Checks that every segment from any place on is the one a conversion from 0 gives: its number, its time and how
/// many pictures it has; and that a film joined from two conversions has every picture once and its sound in step.
/// `earlier`: each conversion is begun a segment earlier than the first taken from it.
fn the_same_from_anywhere(
    file: &[u8],
    formats: (&str, &str),
    listed: &[(u64, u64)],
    handed_on: bool,
    earlier: bool,
) {
    let times: Vec<u64> = listed.iter().map(|(time, _)| *time).collect();
    let at = handed_on.then_some(times.as_slice());
    let whole = converted(file, formats, 0, at);
    let numbers: Vec<u64> = whole.iter().map(|segment| segment.number).collect();
    assert_eq!(numbers, (0..listed.len() as u64).collect::<Vec<_>>());
    let every = track(&whole.iter().collect::<Vec<_>>(), "picture");
    assert_eq!(every.count, 250);
    for (n, time) in times.iter().enumerate().skip(1) {
        let begun = if earlier { times[n - 1] } else { *time };
        let here = converted(file, formats, begun, at);
        let here: Vec<&Segment> = here
            .iter()
            .filter(|segment| segment.whole && segment.number >= n as u64)
            .collect();
        assert_eq!(here.len(), listed.len() - n, "from {time}");
        for (segment, other) in here.iter().zip(&whole[n..]) {
            assert_eq!(
                (segment.number, segment.time_ms),
                (other.number, other.time_ms),
                "from {time}"
            );
            assert_eq!(
                track(&[segment], "picture").count,
                track(&[other], "picture").count,
                "segment {} from {time}",
                segment.number
            );
        }
        let joined: Vec<&Segment> = whole[..n].iter().chain(here.iter().copied()).collect();
        assert_eq!(track(&joined, "picture").count, 250, "joined at {time}");
        let (before, after) = (track(&joined[..n], "sound"), track(&joined[n..], "sound"));
        let apart = after.first - before.end;
        assert!(
            apart.abs() < 0.04,
            "joined at {time}: the sound is {apart} s apart"
        );
    }
}

/// Ten seconds of pictures at 25 a second, with `sound`.
fn film(sound: &str, channels: u32, encoder: Option<&str>) -> Sample {
    Sample {
        pictures: 250,
        sound_encoder: sound.to_string(),
        channels,
        encoder: encoder.map(str::to_string),
        ..Sample::new("video/x-matroska", 320, 180)
    }
}

#[test]
fn pictures_handed_on_are_cut_where_the_file_can_be_begun() {
    cibucan::testing::within(600, || {
        let sample = Sample {
            b_frames: Some(0),
            ..film("ac3", 6, None)
        };
        let stream = made(&sample);
        let matroska = sample::cued_matroska(&stream).expect("written");
        let mp4 = sample::plain_mp4(&stream, false).expect("written");
        for (file, from) in [
            (matroska, "video/x-matroska; codecs=\"avc1, ac-3\""),
            (mp4, "video/mp4; codecs=\"avc1, ac-3\""),
        ] {
            let places = slice::places(Cursor::new(&file)).expect("places");
            assert!(places.begins_ms.len() > 3, "{places:?}");
            let duration = places.duration_ms.expect("a duration");
            assert!(duration.abs_diff(10_000) < 100, "{duration}");
            let listed = segments_at(&places.begins_ms, 10_000);
            the_same_from_anywhere(&file, (from, STREAM), &listed, true, false);
        }
    });
}

#[test]
fn h264_as_its_encoder_orders_it_is_the_same_when_the_conversion_begins_a_segment_earlier() {
    cibucan::testing::within(600, || {
        let file = sample::cued_matroska(&made(&film("ac3", 2, None))).expect("written");
        let places = slice::places(Cursor::new(&file)).expect("places");
        let listed = segments_at(&places.begins_ms, 10_000);
        assert!(listed.len() > 3, "{places:?}");
        let formats = ("video/x-matroska; codecs=\"avc1, ac-3\"", STREAM);
        the_same_from_anywhere(&file, formats, &listed, true, true);
    });
}

#[test]
fn pictures_encoded_are_cut_on_the_clock() {
    cibucan::testing::within(600, || {
        let file = made(&film("mp2", 2, Some("mpeg2video")));
        let from = "video/x-matroska; codecs=\"mp4v.61, mp4a.6B\"";
        the_same_from_anywhere(&file, (from, STREAM), &segments_of(10_000), false, false);
    });
}

#[test]
fn b_pictures_are_in_step_with_their_sound_when_the_conversion_begins_a_segment_earlier() {
    cibucan::testing::within(600, || {
        // A picture shown after others that follow it in the file is written before the sound of up to those pictures'
        // time: that sound belongs to its segment, and the file has it before the place the picture is at.
        let sample = Sample {
            b_frames: Some(2),
            ..film("ac3", 2, Some("mpeg2video"))
        };
        let file = sample::cued_matroska(&made(&sample)).expect("written");
        let places = slice::places(Cursor::new(&file)).expect("places");
        let listed = segments_at(&places.begins_ms, 10_000);
        assert!(listed.len() > 3, "{places:?}");
        let formats = (
            "video/x-matroska; codecs=\"mp4v.61, ac-3\"",
            "video/mp2t; codecs=\"mp4v.61, mp4a.40.2\"",
        );
        the_same_from_anywhere(&file, formats, &listed, true, true);
    });
}
