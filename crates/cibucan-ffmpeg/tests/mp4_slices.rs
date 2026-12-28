//! An MP4 begun anywhere: plain MP4s made here with the build's own encoders, sliced from a time by
//! `cibucan_kit::slice`, and read back by the libraries. For each: the first picture is shown where the slice says it
//! begins, within a picture, and the sound begins with it.

#![cfg(feature = "library")]

use std::io::{Cursor, Read};
use std::path::PathBuf;

use cibucan_ffmpeg::steps::Library;
use cibucan_ffmpeg::steps::sample::{self, Probed, Sample};

/// A picture at 25 a second, in seconds.
const PICTURE: f64 = 0.04;
/// A block of AAC at 48 kHz, in seconds.
const BLOCK: f64 = 1024.0 / 48_000.0;

fn library() -> Library {
    Library::with_worker(Some(PathBuf::from(env!(
        "CARGO_BIN_EXE_cibucan-ffmpeg-worker"
    ))))
}

/// Ten seconds of `sample`, a sync picture every two, written as a plain MP4.
fn film(sample: Sample, moov_first: bool) -> Vec<u8> {
    let made = sample::make(
        &library(),
        &Sample {
            pictures: 250,
            ..sample
        },
    )
    .expect("made");
    sample::plain_mp4(&made, moov_first).expect("written as MP4")
}

fn matroska() -> Sample {
    Sample::new("video/x-matroska", 320, 180)
}

/// The slice of `file` from `at_ms`, where it begins, and what the libraries read of it.
fn sliced(file: &[u8], at_ms: u64) -> (u64, Vec<Probed>) {
    let mut slice = cibucan_kit::slice::open(Cursor::new(file.to_vec()), at_ms).expect("sliced");
    let mut bytes = Vec::new();
    slice.read_to_end(&mut bytes).expect("read");
    let probed =
        sample::probe(&bytes).unwrap_or_else(|why| panic!("read back from {at_ms}: {why}"));
    (slice.begins_at_ms(), probed)
}

/// `begins` is the sync picture at `at` on the item's clock: the edit lists may move it by a block of sound the
/// encoder put first.
fn near(begins: u64, at: u64, what: &str) {
    assert!(
        begins.abs_diff(at) < 40,
        "{what}: begins at {begins}, not {at}"
    );
}

fn track<'a>(probed: &'a [Probed], medium: &str) -> Vec<&'a Probed> {
    probed
        .iter()
        .filter(|track| track.medium == medium)
        .collect()
}

/// The first picture is shown where the slice begins, and every sound track begins with it, at most a block before.
fn begins_in_step(begins: u64, probed: &[Probed], what: &str) {
    let begins = begins as f64 / 1000.0;
    for picture in track(probed, "picture") {
        assert!(
            (picture.first - begins).abs() < PICTURE,
            "{what}: the first picture at {} of {begins}",
            picture.first
        );
    }
    for sound in track(probed, "sound") {
        assert!(
            sound.first <= begins + BLOCK && begins - sound.first <= 2.0 * BLOCK,
            "{what}: the sound at {} of {begins}",
            sound.first
        );
    }
}

#[test]
fn a_film_is_begun_at_0_in_the_middle_at_the_end_and_past_it_with_its_moov_first_or_last() {
    cibucan::testing::within(600, || {
        for moov_first in [true, false] {
            let file = film(matroska(), moov_first);
            for (at, begins_at) in [(0, 0), (5_000, 4_000), (9_960, 8_000), (60_000, 8_000)] {
                let what = format!("moov first {moov_first}, at {at}");
                let (begins, probed) = sliced(&file, at);
                near(begins, begins_at, &what);
                begins_in_step(begins, &probed, &what);
                let pictures = track(&probed, "picture")[0];
                assert_eq!(
                    pictures.count as u64,
                    (10_000 - begins_at) / 40,
                    "{what}: every picture from there"
                );
                let sound = track(&probed, "sound")[0];
                assert!(
                    (sound.end - 10.0).abs() < 2.0 * BLOCK,
                    "{what}: the sound to its end, {}",
                    sound.end
                );
            }
        }
    });
}

#[test]
fn sound_alone_is_begun_at_its_block_at_or_before_the_time() {
    cibucan::testing::within(600, || {
        let file = film(
            Sample {
                picture: false,
                ..matroska()
            },
            true,
        );
        let (begins, probed) = sliced(&file, 5_000);
        assert!((4_978..=5_000).contains(&begins), "{begins}");
        let sound = track(&probed, "sound")[0];
        assert!(
            (sound.first - begins as f64 / 1000.0).abs() < 0.001,
            "{}",
            sound.first
        );
    });
}

#[test]
fn b_pictures_and_their_edit_list_are_shown_where_the_slice_begins() {
    cibucan::testing::within(600, || {
        let file = film(
            Sample {
                b_frames: Some(2),
                ..matroska()
            },
            false,
        );
        for at in [0, 4_100, 7_000] {
            let (begins, probed) = sliced(&file, at);
            near(begins, at / 2_000 * 2_000, "B pictures");
            begins_in_step(begins, &probed, &format!("B pictures at {at}"));
        }
    });
}

#[test]
fn sound_ahead_of_the_pictures_keeps_its_lead_through_the_edit_list() {
    cibucan::testing::within(600, || {
        // The pictures begin a second after the sound: an empty edit before them.
        let file = film(
            Sample {
                sound_lead: 1,
                ..matroska()
            },
            true,
        );
        let (begins, probed) = sliced(&file, 0);
        let pictures = track(&probed, "picture")[0];
        let sound = track(&probed, "sound")[0];
        assert!(
            (pictures.first - sound.first - 1.0).abs() < PICTURE,
            "{} after {}",
            pictures.first,
            sound.first
        );
        // The sound before the first picture is there, and what is said is where that picture is.
        assert!(
            (begins as f64 / 1000.0 - pictures.first).abs() < 0.002,
            "{begins} of {}",
            pictures.first
        );
        let (begins, probed) = sliced(&file, 6_000);
        near(begins, 5_000, "a second of sound first");
        begins_in_step(begins, &probed, "a second of sound first, at 6 s");
    });
}

#[test]
fn two_sound_tracks_begin_together() {
    cibucan::testing::within(600, || {
        let file = film(
            Sample {
                sound_tracks: 2,
                ..matroska()
            },
            false,
        );
        let (begins, probed) = sliced(&file, 3_000);
        near(begins, 2_000, "two sounds");
        assert_eq!(track(&probed, "sound").len(), 2);
        begins_in_step(begins, &probed, "two sounds");
    });
}
