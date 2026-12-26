//! Slicing a Matroska file at a time: with cues, without them, and an MP4 refused. The files are written here, element
//! by element, and what comes out is read back by `matroska-demuxer`.

use std::io::{Cursor, Read};

use cibucan_kit::slice::{self, SliceError};
use matroska_demuxer::{Frame, MatroskaFile};

/// An element: its id as written, a size of eight bytes, and its body.
fn element(id: u32, body: &[u8]) -> Vec<u8> {
    let id = id.to_be_bytes();
    let skip = id.iter().take_while(|byte| **byte == 0).count();
    let mut bytes = id[skip..].to_vec();
    bytes.push(0x01);
    bytes.extend_from_slice(&(body.len() as u64).to_be_bytes()[1..]);
    bytes.extend_from_slice(body);
    bytes
}

fn unsigned(id: u32, value: u64) -> Vec<u8> {
    element(id, &value.to_be_bytes())
}

fn text(id: u32, value: &str) -> Vec<u8> {
    element(id, value.as_bytes())
}

fn simple_block(relative_ms: i16, key: bool) -> Vec<u8> {
    let mut body = vec![0x81];
    body.extend_from_slice(&relative_ms.to_be_bytes());
    body.push(if key { 0x80 } else { 0x00 });
    body.extend_from_slice(b"picture");
    element(0xA3, &body)
}

/// A file of `clusters` clusters two seconds apart, each a keyframe and a picture a second after it, but those listed
/// in `unkeyed`, whose first picture is not one a decoder can begin at. With cues (and a seek head to them) or not.
fn film(clusters: u64, cues: bool, unkeyed: &[u64]) -> Vec<u8> {
    let header = element(
        0x1A45_DFA3,
        &[
            unsigned(0x4286, 1),
            unsigned(0x42F7, 1),
            unsigned(0x42F2, 4),
            unsigned(0x42F3, 8),
            text(0x4282, "matroska"),
            unsigned(0x4287, 4),
            unsigned(0x4285, 2),
        ]
        .concat(),
    );
    let info = element(
        0x1549_A966,
        &[
            unsigned(0x2A_D7B1, 1_000_000),
            element(0x4489, &((clusters * 2000) as f64).to_be_bytes()),
            text(0x4D80, "test"),
            text(0x5741, "test"),
        ]
        .concat(),
    );
    let tracks = element(
        0x1654_AE6B,
        &element(
            0xAE,
            &[
                unsigned(0xD7, 1),
                unsigned(0x73C5, 1),
                unsigned(0x83, 1),
                text(0x86, "V_TEST"),
                element(0xE0, &[unsigned(0xB0, 64), unsigned(0xBA, 48)].concat()),
            ]
            .concat(),
        ),
    );
    let mut body_clusters = Vec::new();
    let mut positions = Vec::new();
    // The seek head is of a fixed size, so where everything after it is can be said before it is written. It names
    // the info and the tracks as well as the cues, as a muxer's does: a demuxer looks for them there.
    let entry = |id: [u8; 4], at: u64| {
        element(
            0x4DBB,
            &[element(0x53AB, &id), unsigned(0x53AC, at)].concat(),
        )
    };
    let seek_head = |cues_at: u64, info_at: u64, tracks_at: u64| {
        element(
            0x114D_9B74,
            &[
                entry([0x15, 0x49, 0xA9, 0x66], info_at),
                entry([0x16, 0x54, 0xAE, 0x6B], tracks_at),
                entry([0x1C, 0x53, 0xBB, 0x6B], cues_at),
            ]
            .concat(),
        )
    };
    let head = if cues { seek_head(0, 0, 0).len() } else { 0 };
    let lead = head + info.len() + tracks.len();
    for n in 0..clusters {
        positions.push((n * 2000, (lead + body_clusters.len()) as u64));
        let cluster = element(
            0x1F43_B675,
            &[
                unsigned(0xE7, n * 2000),
                simple_block(0, !unkeyed.contains(&n)),
                simple_block(1000, false),
            ]
            .concat(),
        );
        body_clusters.extend(cluster);
    }
    let mut segment = Vec::new();
    if cues {
        let cues_at = (lead + body_clusters.len()) as u64;
        segment.extend(seek_head(cues_at, head as u64, (head + info.len()) as u64));
    }
    segment.extend(info);
    segment.extend(tracks);
    segment.extend(body_clusters);
    if cues {
        let points: Vec<u8> = positions
            .iter()
            .map(|(time, at)| {
                element(
                    0xBB,
                    &[
                        unsigned(0xB3, *time),
                        element(0xB7, &[unsigned(0xF7, 1), unsigned(0xF1, *at)].concat()),
                    ]
                    .concat(),
                )
            })
            .collect::<Vec<_>>()
            .concat();
        segment.extend(element(0x1C53_BB6B, &points));
    }
    [header, element(0x1853_8067, &segment)].concat()
}

/// Every frame's time and whether it is a keyframe, as the demuxer reads the stream.
fn frames(stream: Vec<u8>) -> Vec<(u64, bool)> {
    let mut read = MatroskaFile::open(Cursor::new(stream)).expect("a Matroska stream");
    let mut frame = Frame::default();
    let mut found = Vec::new();
    while read.next_frame(&mut frame).expect("a frame reads") {
        found.push((frame.timestamp, frame.is_keyframe == Some(true)));
    }
    found
}

fn sliced(file: Vec<u8>, at_ms: u64) -> (u64, Vec<u8>) {
    let mut slice = slice::open(Cursor::new(file), at_ms).expect("sliced");
    let mut out = Vec::new();
    slice.read_to_end(&mut out).expect("read");
    (slice.begins_at_ms(), out)
}

#[test]
fn a_file_with_cues_begins_at_the_cluster_the_cue_before_the_time_points_at() {
    let (begins, stream) = sliced(film(10, true, &[]), 9_500);
    assert_eq!(begins, 8_000);
    let frames = frames(stream);
    assert_eq!(frames.first(), Some(&(8_000, true)));
    assert_eq!(frames.len(), 2 * 6);
    assert_eq!(frames.last(), Some(&(19_000, false)));
}

#[test]
fn a_time_on_a_cluster_begins_at_that_cluster_and_zero_at_the_first() {
    assert_eq!(sliced(film(10, true, &[]), 8_000).0, 8_000);
    let (begins, stream) = sliced(film(10, true, &[]), 0);
    assert_eq!(begins, 0);
    assert_eq!(frames(stream).len(), 20);
}

#[test]
fn a_file_without_cues_is_searched_and_comes_to_the_same_place() {
    let (begins, stream) = sliced(film(400, false, &[]), 301_000);
    assert_eq!(begins, 300_000);
    assert_eq!(frames(stream).first(), Some(&(300_000, true)));
}

#[test]
fn without_cues_a_cluster_that_does_not_begin_with_a_keyframe_is_passed_over() {
    let (begins, stream) = sliced(film(10, false, &[4]), 9_000);
    assert_eq!(begins, 6_000);
    assert_eq!(frames(stream).first(), Some(&(6_000, true)));
}

#[test]
fn an_mp4_without_a_movie_is_refused_and_so_is_what_is_not_matroska() {
    let mut mp4 = vec![0, 0, 0, 24];
    mp4.extend_from_slice(b"ftypisom");
    mp4.extend_from_slice(&[0; 12]);
    assert!(matches!(
        slice::open(Cursor::new(mp4), 0),
        Err(SliceError::NotMp4(_))
    ));
    assert!(matches!(
        slice::open(Cursor::new(b"not a film".to_vec()), 0),
        Err(SliceError::NotMatroska(_))
    ));
}
