//! Every conversion made both ways on the same inputs: the same tracks, codecs and counts, times within a tick, key
//! frames in the same places.

use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use std::io::Cursor;
use std::sync::Mutex;

use cibucan::unit::flags;
use cibucan_media::forms::PacketDescription;

use super::super::conversion;
use super::super::sample::{self, Sample};
use super::{library, tracks_of};
use crate::library::Conversion;

/// Bytes written, kept.
#[derive(Clone, Default)]
struct Kept(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Kept {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// One track written: its codec, its packets' times in seconds, those that begin a stretch, and a tick.
struct Written {
    what: String,
    times: Vec<f64>,
    begins: Vec<f64>,
    tick: f64,
}

fn read(bytes: &[u8]) -> Vec<Written> {
    tracks_of(bytes)
        .into_iter()
        .map(|(map, units)| {
            let said = PacketDescription::of(&map).expect("packets");
            let tick = f64::from(said.time_base.num) / f64::from(said.time_base.den);
            let mut times: Vec<f64> = units.iter().map(|unit| unit.start() as f64 * tick).collect();
            times.sort_by(f64::total_cmp);
            Written {
                what: alloc::format!(
                    "{} {} {:?}x{:?} {:?}/{:?} {:?}",
                    said.medium,
                    said.codec,
                    said.width,
                    said.height,
                    said.sample_rate,
                    said.channels,
                    said.language
                ),
                times,
                begins: units
                    .iter()
                    .filter(|unit| unit.flags() & flags::BEGINS != 0)
                    .map(|unit| unit.start() as f64 * tick)
                    .collect(),
                tick,
            }
        })
        .collect()
}

/// What differs between the two, in words.
fn differs(old: &[u8], new: &[u8], placed: bool) -> Vec<String> {
    let (old, new) = (read(old), read(new));
    let mut found = Vec::new();
    if old.len() != new.len() {
        found.push(alloc::format!("{} tracks, now {}", old.len(), new.len()));
        return found;
    }
    // Where neither keeps the input's clock, what is first is at the container's beginning in both.
    let first = |tracks: &[Written]| {
        let firsts = tracks.iter().filter_map(|track| track.times.first().copied());
        if placed { 0.0 } else { firsts.fold(f64::INFINITY, f64::min) }
    };
    let (from_old, from_new) = (first(&old), first(&new));
    for (old, new) in old.iter().zip(&new) {
        if old.what != new.what {
            found.push(alloc::format!("`{}`, now `{}`", old.what, new.what));
        }
        let what = &new.what;
        if old.times.len() != new.times.len() {
            found.push(alloc::format!(
                "{what}: {} packets, now {}; from {:?}, now {:?}; to {:?}, now {:?}",
                old.times.len(),
                new.times.len(),
                old.times.first().map(|at| at - from_old),
                new.times.first().map(|at| at - from_new),
                old.times.last().map(|at| at - from_old),
                new.times.last().map(|at| at - from_new),
            ));
            continue;
        }
        let near = 1.5 * old.tick.max(new.tick).max(1.0 / 90_000.0);
        let apart = |old: &[f64], new: &[f64]| {
            old.iter()
                .zip(new)
                .map(|(old, new)| ((old - from_old) - (new - from_new)).abs())
                .fold(0.0, f64::max)
        };
        let off = apart(&old.times, &new.times);
        if off > near {
            found.push(alloc::format!("{what}: times {off} s apart"));
        }
        let off = apart(&old.begins, &new.begins);
        if old.begins.len() != new.begins.len() || off > near {
            found.push(alloc::format!(
                "{what}: key frames at {:?}, now {:?}",
                &old.begins[..old.begins.len().min(6)],
                &new.begins[..new.begins.len().min(6)]
            ));
        }
    }
    found
}

/// Makes the conversion `words` say of `input` both ways, and answers what differs.
fn both(input: &[u8], words: &[&str]) -> Vec<String> {
    let conversion = Conversion::from_words(words.iter().map(ToString::to_string)).expect("words");
    let (old, new) = (Kept::default(), Kept::default());
    let was = conversion.run(Cursor::new(input.to_vec()), old.clone());
    let is = conversion::run(&conversion, Cursor::new(input.to_vec()), new.clone());
    if was != is {
        return alloc::vec![alloc::format!("{was:?}, now {is:?}")];
    }
    if was.is_err() {
        return Vec::new();
    }
    // Told where it begins, an output has the input's first frame there, whichever track it is of; it was the first
    // to come out of a decoder. How far the tracks are from each other is the same.
    let placed = words.contains(&"clock=kept") && !words.contains(&"began=600000");
    let (old, new) = (old.0.lock().unwrap(), new.0.lock().unwrap());
    differs(&old, &new, placed)
}

#[test]
fn a_conversion_on_the_parts_is_what_it_was() {
    cibucan::testing::within(1200, || {
        let inputs: Vec<(&str, Vec<u8>)> = [
            ("a transport stream", Sample::new("video/mp2t", 320, 180)),
            ("an MP4", Sample::new("video/mp4", 320, 180)),
            (
                "a Matroska with B pictures and 5.1",
                Sample {
                    sound_encoder: "ac3".into(),
                    channels: 6,
                    encoder: Some("mpeg2video".into()),
                    b_frames: Some(2),
                    ..Sample::new("video/x-matroska", 320, 180)
                },
            ),
        ]
        .into_iter()
        .map(|(name, sample)| {
            let sample = Sample { pictures: 75, ..sample };
            (name, sample::make(library(), &sample).expect("made"))
        })
        .collect();
        let mut jobs: Vec<(usize, Vec<&str>)> = Vec::new();
        for input in 0..inputs.len() {
            for to in ["to=mpegts", "to=mp4", "to=matroska"] {
                for picture in ["picture=none", "picture=copy", "picture=h264", "picture=blank:h264"] {
                    for sound in ["sound=copy", "sound=aac:128", "sound=aac:96:1"] {
                        jobs.push((input, alloc::vec![to, picture, sound]));
                    }
                }
            }
            for alone in [["to=adts", "sound=aac:128"], ["to=mp3", "sound=mp3:128"]] {
                jobs.push((input, alone.to_vec()));
            }
            for to in ["to=mpegts", "to=mp4"] {
                for picture in ["picture=copy", "picture=h264"] {
                    let kept = alloc::vec![to, picture, "sound=aac:128", "clock=kept"];
                    let mut begun = kept.clone();
                    begun.extend(["began=600000", "fragment=500"]);
                    // An input whose clock begins at 0, kept in a transport stream: what an encoder makes before the
                    // sound begins moved every time there by as much, and is left out now.
                    if to != "to=mpegts" {
                        jobs.push((input, kept));
                    }
                    jobs.push((input, begun));
                }
            }
            // Fewer pictures are put on the clock's own steps: told apart only where the tracks begin together.
            if input < 2 {
                jobs.push((input, alloc::vec!["to=mpegts", "picture=h264", "sound=copy", "keyframes=600000", "clock=kept", "began=600000", "fps=12500", "height=90"]));
            }
            jobs.push((input, alloc::vec!["to=mp4", "picture=h264", "sound=copy", "keyframes=source"]));
            jobs.push((input, alloc::vec!["to=mpegts", "picture=copy", "sound=copy", "sound_track=1"]));
        }
        let jobs = Mutex::new(jobs);
        let found = Mutex::new(Vec::new());
        let count = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|threads| {
            for _ in 0..4 {
                threads.spawn(|| {
                    loop {
                        let Some((input, words)) = jobs.lock().unwrap().pop() else {
                            return;
                        };
                        let (name, bytes) = &inputs[input];
                        count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        for why in both(bytes, &words) {
                            let said = alloc::format!("{name} {words:?}: {why}");
                            eprintln!("DIFFERS {said}");
                            found.lock().unwrap().push(said);
                        }
                    }
                });
            }
        });
        let found = found.into_inner().unwrap();
        assert!(found.is_empty(), "{} differences in {count:?}", found.len());
    });
}
