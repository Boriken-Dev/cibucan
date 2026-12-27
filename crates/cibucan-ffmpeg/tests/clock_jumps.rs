//! A frame rate limit across a jump of the input's clock, as a live stream's makes where one is cut to another: no
//! picture is given again to fill the time, none is missing, the sound stays in step and the captions are all there.

#![cfg(feature = "library")]

extern crate alloc;

#[path = "support/broadcast.rs"]
mod broadcast;
#[path = "support/captions.rs"]
mod captioned;
#[path = "support/runs.rs"]
mod runs;

use cibucan_media::Spec;
use cibucan_media::formats::codec::MPEG2;
use cibucan_media::limits::MAX_FRAME_RATE;

use crate::broadcast::{BEGINS_90K, PICTURE_90K, Read, Unit, VIDEO_PID};
use crate::runs::{engine, into_codec, made_by, mapped, stream, ways};

const SECOND: i64 = 90_000;
const HOUR: i64 = 3600 * SECOND;

/// Ten seconds of pictures, a key frame every 15.
const PICTURES: i64 = 300;
/// The key frame the clock jumps at, and the first picture shown on the other side: two are sent after the key frame
/// and shown before it.
const JUMPS_AT: i64 = 150;
const SHOWN_AFTER: i64 = JUMPS_AT - 2;
/// How long one is shown, in milliseconds.
const APART_MS: f64 = PICTURE_90K as f64 / 90.0;

/// The captions of picture `number`; no byte is zero.
fn pair(number: i64) -> [u8; 3] {
    let low = (number % 4) as u8;
    [0xfe, 0x80 | (number / 4) as u8, 0x81 | low << 5]
}

/// The number of the picture whose captions `pair` is.
fn read_pair([_, first, second]: [u8; 3]) -> i64 {
    i64::from(first & 0x7f) * 4 + i64::from(second >> 5 & 3)
}

/// Ten seconds of a broadcast, each picture with captions of its own.
fn broadcast() -> Vec<Unit> {
    let mut units = broadcast::pictures(broadcast::Pictures::mpeg2(0, PICTURES));
    for unit in &mut units {
        let shown = (unit.pts - BEGINS_90K) / PICTURE_90K;
        // The rest is padding, as a broadcast fills a picture's share.
        let mut pairs = vec![pair(shown)];
        pairs.resize(20, [0xfa, 0, 0]);
        captioned::captioned(&mut unit.data, &pairs);
    }
    units.extend(broadcast::sound("ac3", broadcast::SOUND_PID, 0, PICTURES));
    units
}

/// The transport stream of `units`, on a clock that begins at `begins` and jumps `by` where picture [`JUMPS_AT`] is,
/// the sound's `later` than that.
fn jumping(units: &[Unit], begins: i64, by: i64, later: i64) -> Vec<u8> {
    let at = BEGINS_90K + JUMPS_AT * PICTURE_90K;
    let first = units
        .iter()
        .find(|unit| unit.pid == VIDEO_PID && unit.pts == at)
        .expect("a picture there");
    assert!(first.key, "a stream begins again at a key frame");
    let listed = mapped(broadcast::MPEG2_TYPE, broadcast::AC3_TYPE);
    broadcast::transport_moved(&[(0, listed)], units, |unit| {
        let later = if unit.pid == VIDEO_PID { 0 } else { later };
        let jumped = unit.dts >= first.dts + later;
        begins - BEGINS_90K + if jumped { by } else { 0 }
    })
}

/// Fifteen of a broadcast's thirty pictures a second.
fn fewer(kept: bool) -> Spec {
    let mut spec = into_codec(MPEG2, MPEG2);
    spec.limits.set(MAX_FRAME_RATE, 15_000);
    stream(&mut spec).keep_clock = kept.then_some(true);
    spec
}

/// What is wrong with a conversion whose pictures after the jump come `gap_ms` later than one after the other.
fn wrong_with(units: &[Unit], made: &[u8], read: &Read, gap_ms: f64) -> Vec<String> {
    let mut wrong = Vec::new();
    let numbers: Vec<i64> = read.seen.iter().map(|seen| seen.number).collect();
    let (first, last) = (numbers[0], numbers[numbers.len() - 1]);
    let in_turn = numbers
        .windows(2)
        .all(|pair| (1..=4).contains(&(pair[1] - pair[0])));
    if !in_turn || !(140..=160).contains(&numbers.len()) || first > 2 || last < PICTURES - 3 {
        wrong.push(format!("{} pictures: {numbers:?}", numbers.len()));
    }
    // Every picture is where its number puts it, on a clock that jumped by the gap.
    let begins = read.seen[0].at_ms - first as f64 * APART_MS;
    let off = read.seen.iter().map(|seen| {
        let jumped = if seen.number >= SHOWN_AFTER {
            gap_ms
        } else {
            0.0
        };
        (seen.at_ms - begins - seen.number as f64 * APART_MS - jumped).abs()
    });
    let off = off.fold(0.0, f64::max);
    if off > 80.0 {
        wrong.push(format!("a picture is {off:.0} ms from its place"));
    }
    // The sound's last packet is as far from there as it was in the input.
    let sound = units.iter().filter(|unit| unit.pid != VIDEO_PID);
    let sound = sound.map(|unit| unit.pts).max().expect("sound") - BEGINS_90K;
    let heard = read.sounds[0].times_ms.iter().copied();
    let step = heard.fold(f64::MIN, f64::max) - begins - gap_ms - sound as f64 / 90.0;
    if step.abs() > 100.0 {
        wrong.push(format!("the sound is {step:.0} ms from the picture"));
    }
    // Each caption, and the picture it came on.
    let mut captions = Vec::new();
    for (when, pairs) in broadcast::carried(made) {
        let mut seen = read.seen.iter();
        let on = seen.find(|seen| (seen.at_ms - when).abs() < 1.0);
        let on = on.expect("a picture of that time").number;
        let said = pairs.iter().filter(|pair| pair[0] & 0x04 != 0);
        captions.extend(said.map(|pair| (read_pair(*pair), on)));
    }
    let in_turn = captions
        .iter()
        .map(|(of, _)| *of)
        .eq(0..captions.len() as i64);
    // Those of the last pictures have none after them to go on.
    if !in_turn || captions.len() < PICTURES as usize - 3 {
        wrong.push(format!("captions lost: {captions:?}"));
    }
    if captions
        .iter()
        .any(|(of, on)| !(-1..=4).contains(&(on - of)))
    {
        wrong.push(format!("captions far from their picture: {captions:?}"));
    }
    wrong
}

/// A jump: what it is called, whether the clock is kept, how far it goes in seconds, and how much of that is to be
/// seen in the output.
type Jump = (&'static str, bool, i64, i64);

/// Where the clock of a stream that jumps begins.
const BEGINS: i64 = 7 * HOUR;
/// Five seconds, the time to [`JUMPS_AT`], before the 33 bits of a transport stream's clock are at zero again.
const BEFORE_ZERO: i64 = (1 << 33) - JUMPS_AT * PICTURE_90K;

/// Converts a broadcast whose clock jumps in each of these ways on the libraries, and says what is wrong with what
/// came.
fn converted(jumps: &[Jump]) -> Vec<String> {
    let units = broadcast();
    let mut wrong = Vec::new();
    for way in ways().into_iter().filter(|way| *way != "command") {
        let engine = engine(way, |_| {});
        for (what, kept, by, gap) in jumps {
            let input = jumping(&units, BEGINS, by * SECOND, 0);
            let why = match made_by(&engine, fewer(*kept), &input) {
                Err(why) => vec![why],
                Ok((made, read)) => wrong_with(&units, &made, &read, *gap as f64 * 1000.0),
            };
            wrong.extend(why.into_iter().map(|why| format!("{way}: {what}: {why}")));
        }
    }
    wrong
}

#[test]
fn a_kept_clock_that_jumps_forward_repeats_no_picture() {
    let wrong = converted(&[
        ("5 s", true, 5, 5),
        ("a minute", true, 60, 60),
        ("six hours", true, 6 * 3600, 6 * 3600),
    ]);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_counted_clock_goes_on_across_a_jump() {
    let wrong = converted(&[
        // Taken for five seconds of which nothing came.
        ("5 s on", false, 5, 5),
        ("5 s back", false, -5, 0),
        ("a minute on", false, 60, 0),
        ("a minute back", false, -60, 0),
        ("six hours on", false, 6 * 3600, 0),
        ("six hours back", false, -6 * 3600, 0),
    ]);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_sound_that_comes_to_a_jump_later_loses_no_picture() {
    let units = broadcast();
    for way in ways().into_iter().filter(|way| *way != "command") {
        let engine = engine(way, |_| {});
        for by in [60, -60] {
            let input = jumping(&units, BEGINS, by * SECOND, SECOND * 3 / 10);
            let made = made_by(&engine, into_codec(MPEG2, MPEG2), &input);
            let (_, read) = made.unwrap_or_else(|why| panic!("{way}, {by} s: {why}"));
            let numbers: Vec<i64> = read.seen.iter().map(|seen| seen.number).collect();
            assert!(
                numbers.iter().copied().eq(0..PICTURES),
                "{way}, {by} s: {numbers:?}"
            );
        }
    }
}

#[test]
fn a_clock_that_comes_round_to_zero_goes_on() {
    let units = broadcast();
    let input = jumping(&units, BEFORE_ZERO, 0, 0);
    for way in ways().into_iter().filter(|way| *way != "command") {
        let engine = engine(way, |_| {});
        for (kept, starts_at_ms) in [(false, None), (true, None), (true, Some(600_000))] {
            let what = format!("{way}, kept {kept}, from {starts_at_ms:?}");
            let mut spec = fewer(kept);
            stream(&mut spec).starts_at_ms = starts_at_ms;
            let made = made_by(&engine, spec, &input);
            let (made, read) = made.unwrap_or_else(|why| panic!("{what}: {why}"));
            let wrong = wrong_with(&units, &made, &read, 0.0);
            assert!(wrong.is_empty(), "{what}: {wrong:#?}");
            if let Some(starts_at_ms) = starts_at_ms {
                let off = read.seen[0].at_ms - starts_at_ms as f64;
                assert!(off.abs() < 100.0, "{what}: begins {off:.0} ms from there");
            }
        }
    }
}

/// The numbers of the pictures the command makes of a broadcast that jumps `by` seconds on a kept clock; nothing
/// where there is no command to run.
fn by_the_command(by: i64) -> Option<Vec<i64>> {
    ways().into_iter().find(|way| *way == "command")?;
    let input = jumping(&broadcast(), BEGINS, by * SECOND, 0);
    let made = made_by(&engine("command", |_| {}), fewer(true), &input);
    let (_, read) = made.expect("made");
    Some(read.seen.iter().map(|seen| seen.number).collect())
}

#[test]
#[ignore = "the ffmpeg program fills the time without pictures with the last one"]
fn a_kept_clock_that_jumps_forward_repeats_no_picture_by_the_command() {
    if let Some(numbers) = by_the_command(60) {
        assert!(numbers.len() <= 160, "{} pictures", numbers.len());
    }
}

#[test]
#[ignore = "the ffmpeg program gives nothing until the clock is again where it was"]
fn a_kept_clock_that_goes_back_loses_no_picture_by_the_command() {
    if let Some(numbers) = by_the_command(-60) {
        assert!(numbers.len() >= 140, "{} pictures", numbers.len());
    }
}
