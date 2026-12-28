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
    led_film(clusters, cues, unkeyed, 0)
}

/// As [`film`], with each cluster's first picture `lead_ms` after it, a sound standing where the cluster is.
fn led_film(clusters: u64, cues: bool, unkeyed: &[u64], lead_ms: i16) -> Vec<u8> {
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
        // The same block for another track: the number after the size's byte.
        let mut sound = simple_block(0, true);
        sound[9] = 0x82;
        let cluster = element(
            0x1F43_B675,
            &[
                unsigned(0xE7, n * 2000),
                if lead_ms > 0 { sound } else { Vec::new() },
                simple_block(lead_ms, !unkeyed.contains(&n)),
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

/// `file` with its clusters of unknown size, as a stream's are.
fn unsized_clusters(mut file: Vec<u8>) -> Vec<u8> {
    let id = [0x1F, 0x43, 0xB6, 0x75];
    let found: Vec<usize> = (0..file.len() - 12)
        .filter(|at| file[*at..].starts_with(&id))
        .collect();
    for at in found {
        file[at + 5..at + 12].fill(0xFF);
    }
    file
}

#[test]
fn between_two_times_it_ends_before_the_first_cluster_after_the_second() {
    for cues in [true, false] {
        for (what, file) in [
            ("sized", film(400, cues, &[])),
            ("unsized", unsized_clusters(film(400, cues, &[]))),
        ] {
            let read = |at_ms, until_ms| {
                let mut slice =
                    slice::between(Cursor::new(&file), at_ms, until_ms).expect("sliced");
                let mut out = Vec::new();
                slice.read_to_end(&mut out).expect("read");
                (slice.begins_at_ms(), frames(out))
            };
            let named = format!("{what}, cues: {cues}");
            let (begins, found) = read(301_000, 305_500);
            assert_eq!(begins, 300_000, "{named}");
            assert_eq!(found.first(), Some(&(300_000, true)), "{named}");
            assert_eq!(found.last(), Some(&(305_000, false)), "{named}");
            // A cluster that begins at the very time is in it.
            assert_eq!(
                read(301_000, 306_000).1.last(),
                Some(&(307_000, false)),
                "{named}"
            );
            // The cluster it begins with is there whatever the end, and past the file's end it is the rest.
            assert_eq!(read(301_000, 0).1.len(), 2, "{named}");
            assert_eq!(
                read(797_000, 9_000_000).1.last(),
                Some(&(799_000, false)),
                "{named}"
            );
        }
    }
}

#[test]
fn it_begins_at_its_first_picture_not_at_a_sound_before_it() {
    for cues in [false, true] {
        let (begins, _) = sliced(led_film(10, cues, &[], 20), 9_500);
        assert_eq!(begins, 8_020, "cues: {cues}");
    }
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

/// A file whose clusters begin with a picture that is no keyframe and a sound, the keyframe the cue names coming after
/// them: what a muxer that fills its clusters by size writes. Two clusters of four seconds, the keyframe a second in.
fn keyed_within(track_of_cues: u64) -> Vec<u8> {
    let plain = film(1, false, &[]);
    // The header, the info and the tracks of a film as they are: everything before its one cluster.
    let marker = [0x1F, 0x43, 0xB6, 0x75];
    let cluster_at = plain
        .windows(4)
        .position(|bytes| bytes == marker)
        .expect("a cluster");
    let segment_at = plain
        .windows(4)
        .position(|bytes| bytes == [0x18, 0x53, 0x80, 0x67])
        .expect("a segment");
    let lead = &plain[segment_at + 12..cluster_at];
    let sound = |relative_ms: i16| {
        let mut body = vec![0x82];
        body.extend_from_slice(&relative_ms.to_be_bytes());
        body.push(0x80);
        body.extend_from_slice(b"sound");
        element(0xA3, &body)
    };
    // The keyframe in a group: one that refers to no other picture.
    let keyframe = {
        let mut block = vec![0x81];
        block.extend_from_slice(&1000i16.to_be_bytes());
        block.push(0);
        block.extend_from_slice(b"keyframe");
        element(0xA0, &element(0xA1, &block))
    };
    let mut clusters = Vec::new();
    for n in 0..2u64 {
        clusters.extend(element(
            0x1F43_B675,
            &[
                unsigned(0xE7, n * 4000),
                simple_block(0, false),
                sound(0),
                sound(1010),
                keyframe.clone(),
                sound(1500),
                simple_block(2000, false),
            ]
            .concat(),
        ));
    }
    // Cues before the clusters are found without a seek head; their size moves every cluster by as much.
    let size = clusters.len() as u64 / 2;
    let cues = |before: u64| {
        let points: Vec<Vec<u8>> = (0..2u64)
            .map(|n| {
                let at = lead.len() as u64 + before + n * size;
                let place = [unsigned(0xF7, track_of_cues), unsigned(0xF1, at)].concat();
                element(
                    0xBB,
                    &[unsigned(0xB3, n * 4000 + 1000), element(0xB7, &place)].concat(),
                )
            })
            .collect();
        element(0x1C53_BB6B, &points.concat())
    };
    let mut segment = lead.to_vec();
    segment.extend(cues(cues(0).len() as u64));
    segment.extend(clusters);
    [plain[..segment_at].to_vec(), element(0x1853_8067, &segment)].concat()
}

#[test]
fn a_keyframe_in_the_middle_of_its_cluster_is_what_the_slice_begins_with() {
    let file = keyed_within(1);
    let places = slice::places(Cursor::new(&file)).expect("places");
    assert_eq!(places.begins_ms, [1_000, 5_000]);
    let (begins, stream) = sliced(file, 5_000);
    assert_eq!(begins, 5_000);
    // The keyframe first, then the sound of its time that came before it, then the rest; nothing older.
    assert_eq!(
        frames(stream)
            .iter()
            .map(|(time, _)| *time)
            .collect::<Vec<_>>(),
        [5_000, 5_010, 5_500, 6_000]
    );
}

#[test]
fn a_file_is_begun_exactly_at_each_of_its_places() {
    let file = film(10, true, &[]);
    let places = slice::places(Cursor::new(&file)).expect("places");
    assert_eq!(places.duration_ms, Some(20_000));
    assert_eq!(
        places.begins_ms,
        (0..10).map(|n| n * 2_000).collect::<Vec<u64>>()
    );
    for at in places.begins_ms {
        assert_eq!(sliced(file.clone(), at).0, at);
    }
}

#[test]
fn a_file_without_cues_of_its_picture_has_no_places_and_is_not_scanned_for_them() {
    let file = film(400, false, &[]);
    let mut counted = Counted {
        file: Cursor::new(file),
        read: 0,
    };
    let places = slice::places(&mut counted).expect("places");
    assert!(places.begins_ms.is_empty());
    assert_eq!(places.duration_ms, Some(800_000));
    assert!(counted.read < 16 * 1024, "{} bytes read", counted.read);
    // Cues of another track say nothing of the picture.
    let places = slice::places(Cursor::new(keyed_within(2))).expect("places");
    assert!(places.begins_ms.is_empty());
}

/// A file that counts what is read of it.
struct Counted {
    file: Cursor<Vec<u8>>,
    read: usize,
}

impl Read for Counted {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let got = self.file.read(buffer)?;
        self.read += got;
        Ok(got)
    }
}

impl std::io::Seek for Counted {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        self.file.seek(to)
    }
}
