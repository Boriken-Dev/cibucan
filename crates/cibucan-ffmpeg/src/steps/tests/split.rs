//! Which tracks a split gives, how it describes sound that says itself in every frame, and what it does with a
//! container a broadcast damaged.

use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::io::Read;

use cibucan_media::formats::medium;

use super::super::parts::{Reading, Sounds, Split, Tracks, options_of};
use super::super::rules::Clock;
use super::super::sample::{self, Sample};
use super::clock::split_all;
use super::library;
use crate::raw;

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

/// A reader that hands out a little at a time and counts what was taken of it.
struct Counted(std::io::Cursor<Vec<u8>>, Arc<AtomicUsize>);

impl Read for Counted {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        let most = into.len().min(4096);
        let taken = self.0.read(&mut into[..most])?;
        self.1.fetch_add(taken, Ordering::Relaxed);
        Ok(taken)
    }
}

#[test]
fn a_live_input_is_looked_at_for_fewer_pictures() {
    let made = sample::make(
        library(),
        &Sample {
            busy: true,
            ..Sample::new("video/mp2t", 320, 180)
        },
    )
    .expect("made");
    let looked = |live: bool| {
        let taken = Arc::new(AtomicUsize::new(0));
        let reader = Counted(std::io::Cursor::new(made.clone()), Arc::clone(&taken));
        let reading = Reading {
            look: Some(2_000_000),
            live,
            ..Reading::default()
        };
        let input = raw::input_from(Box::new(reader), options_of(&reading)).expect("opened");
        let rate = input.streams().next().expect("a picture").rate();
        (taken.load(Ordering::Relaxed), rate)
    };
    let ((live, live_rate), (whole, whole_rate)) = (looked(true), looked(false));
    assert!(
        live < whole,
        "{live} bytes looked at live, {whole} of one all there"
    );
    assert_eq!(live_rate, whole_rate);
}

/// Frames of sound that share a transport stream's packet have no time of their own, and a short look ends before the
/// libraries know their length: the split times them.
#[test]
fn every_frame_of_sound_has_its_time_after_a_short_look() {
    // At 60 pictures a second, the pictures looked at are over before the second packet of sound.
    let made = sample::make(
        library(),
        &Sample {
            rate: 60,
            pictures: 120,
            ..Sample::new("video/mp2t", 320, 180)
        },
    )
    .expect("made");
    let made = sample::packed_ts(&made).expect("packed");
    let sound = |live: bool| {
        let reading = Reading {
            look: Some(2_000_000),
            live,
            ..Reading::default()
        };
        let tracks = split_all(&made, reading).expect("split");
        let sound = tracks
            .into_iter()
            .find(|(described, _)| described.medium == medium::SOUND);
        sound.expect("sound").1
    };
    let (live, whole) = (sound(true), sound(false));
    assert!(live.windows(2).all(|two| two[1].1 > two[0].1), "{live:?}");
    assert_eq!(live, whole);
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
        live: false,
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
    let joined = &longer[longer.len() / 4 / 188 * 188..];
    let tracks = split_all(joined, reading.clone()).expect("joined");
    let (described, times) = &tracks[0];
    assert_eq!(described.medium, medium::PICTURE);
    let first = |times: &[(i64, i64)]| times.iter().map(|(shown, _)| *shown).min();
    assert_eq!(first(times), Some(0));
    assert!(
        (45..=52).contains(&times.len()),
        "{} pictures from the second key frame",
        times.len()
    );
    // MPEG-2 as it is broadcast: pictures sent after a key frame are shown before it, made from ones before it.
    // Where that key frame is the first there is, they cannot be decoded and are not given.
    let open = sample::make(
        library(),
        &Sample {
            pictures: 100,
            sound: false,
            encoder: Some("mpeg2video".to_string()),
            b_frames: Some(2),
            ..Sample::new("video/mp2t", 320, 180)
        },
    )
    .expect("made");
    let joined = &open[open.len() / 4 / 188 * 188..];
    let everything = Reading {
        clock: Clock::AsIs,
        shown: false,
        ..reading.clone()
    };
    let all = split_all(joined, everything).expect("joined");
    let given = split_all(joined, reading).expect("joined");
    let times = &given[0].1;
    assert_eq!(first(times), Some(0), "{times:?}");
    assert_eq!(times[0].0, 0, "the key frame is the first shown");
    assert!(times.len() > 30 && times.len() < all[0].1.len());
}
