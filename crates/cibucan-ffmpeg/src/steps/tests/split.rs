//! Which tracks a split gives, how it describes sound that says itself in every frame, and what it does with a
//! container a broadcast damaged.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use cibucan_media::formats::medium;

use super::super::parts::{Reading, Sounds, Split, Tracks};
use super::super::rules::Clock;
use super::super::sample::{self, Sample};
use super::clock::split_all;
use super::library;

/// The mediums and codecs of the tracks `reading` gives of `bytes`, and how many packets.
fn given(bytes: &[u8], reading: Reading) -> Result<Vec<(String, String, usize)>, String> {
    Ok(split_all(bytes, reading)?
        .into_iter()
        .map(|(described, times)| (described.medium, described.codec, times.len()))
        .collect())
}

fn of(picture: Option<u32>, sounds: Sounds) -> Reading {
    Reading {
        tracks: Tracks::Of { picture, sounds },
        ..Reading::default()
    }
}

#[test]
fn the_tracks_asked_for_by_number_or_every_sound_are_what_a_split_gives() {
    let film = sample::make(
        library(),
        &Sample {
            sound_tracks: 3,
            subtitles: true,
            ..Sample::new("video/x-matroska", 320, 180)
        },
    )
    .expect("made");
    let mediums = |reading| -> Vec<String> {
        given(&film, reading)
            .expect("split")
            .into_iter()
            .map(|(medium, _, packets)| {
                assert!(packets > 0);
                medium
            })
            .collect()
    };
    let (picture, sound) = (medium::PICTURE, medium::SOUND);
    assert_eq!(
        mediums(of(Some(0), Sounds::Every)),
        [picture, sound, sound, sound]
    );
    assert_eq!(mediums(of(Some(0), Sounds::Number(2))), [picture, sound]);
    assert_eq!(mediums(of(None, Sounds::Number(0))), [sound]);
    assert_eq!(
        given(&film, of(Some(0), Sounds::Number(3))),
        Err("the input has no sound track 3".to_string())
    );
    assert_eq!(
        given(&film, of(Some(1), Sounds::Number(0))),
        Err("the input has no picture track 1".to_string())
    );
    // A first track the container has none of is no error: there is no such output.
    let alone = sample::make(
        library(),
        &Sample {
            picture: false,
            ..Sample::new("audio/mp4", 320, 180)
        },
    )
    .expect("made");
    let tracks = given(&alone, of(Some(0), Sounds::Number(0))).expect("split");
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].0, sound);
}

#[test]
fn a_split_reads_a_reader_of_its_own_as_it_reads_units() {
    let made = sample::make(library(), &Sample::new("video/mp4", 320, 180)).expect("made");
    let units = given(&made, Reading::default()).expect("split");
    let mut split = Split::over(
        alloc::boxed::Box::new(std::io::Cursor::new(made)),
        alloc::sync::Arc::new(|| {}),
        Reading::default(),
    )
    .expect("a split");
    let mut counts = [0usize; 2];
    while split.reading() {
        for (output, count) in counts.iter_mut().enumerate() {
            while super::Part::take(&mut split, output as u32)
                .expect("read")
                .is_some()
            {
                *count += 1;
            }
        }
        std::thread::yield_now();
    }
    assert!(split.headed().expect("read"));
    assert_eq!(
        counts.to_vec(),
        units.iter().map(|track| track.2).collect::<Vec<_>>()
    );
}

#[test]
fn a_damaged_broadcast_is_read_on_to_its_end_and_pictures_begin_where_one_can_be_decoded() {
    let whole = sample::make(library(), &Sample::new("video/mp2t", 320, 180)).expect("made");
    let mut damaged = whole.clone();
    // Three packets of the transport stream in the middle are noise, and one's bytes are gone.
    let middle = damaged.len() / 2 / 188 * 188;
    for (at, byte) in damaged[middle..middle + 3 * 188].iter_mut().enumerate() {
        *byte = (at * 37) as u8;
    }
    damaged.drain(middle + 1000..middle + 1100);
    let reading = Reading {
        clock: Clock::Counted,
        tracks: Tracks::Of {
            picture: Some(0),
            sounds: Sounds::Number(0),
        },
        look: Some(2_000_000),
        damaged: true,
        shown: true,
    };
    let sent = given(&whole, reading.clone()).expect("split")[0].2;
    let pictures = given(&damaged, reading.clone()).expect("read on")[0].2;
    assert!(
        pictures + 8 >= sent && pictures > 30,
        "{pictures} of {sent}"
    );
    // Joined after its first key frame, what comes before the next begins no clock and is not given.
    let longer = sample::make(
        library(),
        &Sample {
            pictures: 100,
            sound: false,
            ..Sample::new("video/mp2t", 320, 180)
        },
    )
    .expect("made");
    let tracks = split_all(&longer[longer.len() / 4 / 188 * 188..], reading).expect("joined");
    let (described, times) = &tracks[0];
    assert_eq!(described.medium, medium::PICTURE);
    assert_eq!(times.iter().min(), Some(&0));
    assert!(
        (45..=52).contains(&times.len()),
        "{} pictures from the second key frame",
        times.len()
    );
}
