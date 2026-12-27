//! A frame rate limit across a jump of the input's clock, as a live stream's makes where one is cut to another: no
//! picture is given again to fill the time, none is missing, the sound stays in step and the captions are all there.

#![cfg(feature = "library")]

extern crate alloc;

use alloc::sync::Arc;
use std::sync::Mutex;

use cibucan::guatiao::library::ProviderError;
use cibucan::run::{Chain, Drain, Ended, Feed, Gone, Options, Waker};
use cibucan::unit::{Slots, Unit as Piece, unit_of_vec};
use cibucan::{Source, Step};
#[path = "support/broadcast.rs"]
mod broadcast;
#[path = "support/captions.rs"]
mod captioned;
#[path = "support/runs.rs"]
mod runs;

use cibucan_ffmpeg::{FfmpegConfig, FfmpegConverter, FfmpegStep};
use cibucan_media::formats::codec::{AAC, AC3, MPEG2};
use cibucan_media::limits::{MAX_FRAME_RATE, MAX_RATE_KBPS};
use cibucan_media::{ByteConverter, Spec, ability_for, edges, error, readiness};

use crate::broadcast::{BEGINS_90K, PICTURE_90K, Read, Unit, VIDEO_PID};
use crate::runs::{engine, into_codec, made_by, mapped, mp4, spec, stream, ts, ways};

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

/// Ten seconds of a broadcast as [`broadcast`] makes, without captions, its pictures each shown `each` times as long:
/// thirty a second for 1, fifteen for 2.
fn source(each: i64) -> Vec<Unit> {
    let mut units = broadcast::pictures(broadcast::Pictures::mpeg2(0, PICTURES / each));
    for unit in &mut units {
        unit.pts = BEGINS_90K + (unit.pts - BEGINS_90K) * each;
        unit.dts = BEGINS_90K + (unit.dts - BEGINS_90K) * each;
    }
    units.extend(broadcast::sound("ac3", broadcast::SOUND_PID, 0, PICTURES));
    units
}

/// When the picture the clock jumps at is sent.
fn jump_sent(units: &[Unit]) -> i64 {
    let at = BEGINS_90K + JUMPS_AT * PICTURE_90K;
    let picture = units
        .iter()
        .find(|unit| unit.pid == VIDEO_PID && unit.pts == at);
    picture.expect("a picture there").dts
}

/// The stream [`jumping`] a minute back makes of `units`, and what of it is on the clock from before the jump.
fn jumped_and_before(units: &[Unit], later: i64) -> (Vec<u8>, Vec<u8>) {
    let jumped = jumping(units, BEGINS, -60 * SECOND, later);
    let sent = jump_sent(units);
    let before: Vec<Unit> = units
        .iter()
        .filter(|unit| unit.dts < sent + if unit.pid == VIDEO_PID { 0 } else { later })
        .cloned()
        .collect();
    let listed = mapped(broadcast::MPEG2_TYPE, broadcast::AC3_TYPE);
    let before = broadcast::transport_moved(&[(0, listed)], &before, |_| BEGINS - BEGINS_90K);
    (jumped, before)
}

/// Gives a session of `spec` all of `input` as fast as it takes it, and ends the input if `ends`: what it made, and
/// the error it stopped with. Once half of `pauses_at` bytes came, nothing is read for twelve seconds.
fn stopped_by(
    engine: &FfmpegConverter,
    spec: Spec,
    input: &[u8],
    ends: bool,
    mut pauses_at: Option<usize>,
) -> (Vec<u8>, Option<ProviderError>) {
    let mut session = engine.open(spec).expect("opened");
    let (mut made, mut buffer) = (Vec::new(), vec![0u8; 64 * 1024]);
    let (mut written, mut ended) = (0, false);
    loop {
        if pauses_at.is_some_and(|whole| made.len() > whole / 2) {
            std::thread::sleep(core::time::Duration::from_secs(12));
            pauses_at = None;
        }
        let offering = written < input.len() || (ends && !ended);
        let interest = readiness::READABLE | if offering { readiness::WRITABLE } else { 0 };
        let state = match session.poll(interest, 100) {
            Ok(state) => state,
            Err(why) => return (made, Some(why)),
        };
        if offering && state & readiness::WRITABLE != 0 {
            let went = if written < input.len() {
                let chunk = &input[written..input.len().min(written + 32 * 1024)];
                session
                    .write(chunk)
                    .map(|taken| written += usize::try_from(taken).expect("what was taken"))
            } else {
                ended = true;
                session.end_input()
            };
            if let Err(why) = went {
                return (made, Some(why));
            }
        }
        if state & readiness::READABLE != 0 {
            match session.read(&mut buffer) {
                Ok(read) => made.extend_from_slice(&buffer[..usize::try_from(read).expect("read")]),
                Err(why) => return (made, Some(why)),
            }
        } else if state & readiness::ENDED != 0 {
            return (made, None);
        }
    }
}

/// The pictures of a result, by number, and how many packets of sound it has.
fn had(made: &[u8]) -> Result<(Vec<i64>, usize), String> {
    let read = broadcast::read(made)?;
    let numbers = read.seen.iter().map(|seen| seen.number).collect();
    Ok((numbers, read.sounds[0].times_ms.len()))
}

/// Everything copied from a transport stream into `to`, on a kept clock.
fn copied(to: String) -> Spec {
    let mut spec = spec(ts(MPEG2, AC3), to);
    stream(&mut spec).keep_clock = Some(true);
    spec
}

/// Encoded again into `to`, on a kept clock, held to fifteen pictures a second if `fewer`.
fn encoded(to: String, fewer: bool) -> Spec {
    let mut spec = into_codec(MPEG2, MPEG2);
    spec.to = to;
    if fewer {
        spec.limits.set(MAX_FRAME_RATE, 15_000);
    }
    stream(&mut spec).keep_clock = Some(true);
    spec
}

/// The conversions on a kept clock, which only a transport stream and MP4 keep, that stop at a clock that went back.
fn kept() -> Vec<(&'static str, Spec)> {
    vec![
        ("encoded into TS", encoded(ts(MPEG2, AAC), false)),
        ("encoded into TS, fewer", encoded(ts(MPEG2, AAC), true)),
        ("encoded into MP4", encoded(mp4(MPEG2, AAC), false)),
        ("copied into TS", copied(ts(MPEG2, AC3))),
        ("copied into MP4", copied(mp4(MPEG2, AC3))),
    ]
}

/// What is wrong with a session of `spec` given `jumped`: it must stop with the code for a clock that went back, and
/// have made what a session given `before` alone makes, less `short` packets of sound at most.
fn against_what_came_before(
    engine: &FfmpegConverter,
    spec: &Spec,
    (jumped, before): (&[u8], &[u8]),
    ends: bool,
    short: usize,
) -> Vec<String> {
    let whole = match made_by(engine, spec.clone(), before) {
        Ok((whole, _)) => whole,
        Err(why) => return vec![format!("of what came before alone: {why}")],
    };
    let (made, why) = stopped_by(engine, spec.clone(), jumped, ends, None);
    let mut wrong = Vec::new();
    match why {
        Some(why) if error::is_clock_went_back(&why) => {}
        other => wrong.push(format!("stopped with {other:?}")),
    }
    let (numbers, sounds) = had(&whole).expect("read");
    match had(&made) {
        Err(why) => wrong.push(why),
        Ok((made, heard)) => {
            if made != numbers {
                wrong.push(format!(
                    "{} pictures to {:?}, not {} to {:?}",
                    made.len(),
                    made.last(),
                    numbers.len(),
                    numbers.last()
                ));
            }
            if heard > sounds || heard + short < sounds {
                wrong.push(format!("{heard} packets of sound, not {sounds}"));
            }
        }
    }
    wrong
}

/// Checks that a session of `way` writes everything from before a clock that went back, and then says it by its code.
fn finishes_and_then_says(way: &str) {
    let engine = engine(way, |_| {});
    let mut wrong = Vec::new();
    for each in [1, 2] {
        let units = source(each);
        let (jumped, before) = jumped_and_before(&units, 0);
        // All that was sent before the jump is what the other is compared with.
        let (numbers, _) = had(&before).expect("read");
        assert!(
            numbers.iter().copied().eq(0..JUMPS_AT / each - 2),
            "{numbers:?}"
        );
        for (what, spec) in kept() {
            let found = against_what_came_before(&engine, &spec, (&jumped, &before), true, 0);
            let found = found.into_iter();
            wrong.extend(found.map(|why| format!("{way}, {} a second, {what}: {why}", 30 / each)));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_byte_session_finishes_what_came_before_a_kept_clock_went_back() {
    cibucan::testing::within(600, || finishes_and_then_says("library"));
}

#[test]
fn the_worker_finishes_what_came_before_a_kept_clock_went_back() {
    cibucan::testing::within(600, || finishes_and_then_says("worker"));
}

#[test]
fn a_sound_that_comes_to_the_jump_apart_from_the_picture_is_all_written() {
    cibucan::testing::within(600, || {
        let units = source(1);
        let mut wrong = Vec::new();
        for way in ["library", "worker"] {
            let engine = engine(way, |_| {});
            for later in [-SECOND * 3 / 10, SECOND * 3 / 10, 2 * SECOND] {
                let (jumped, before) = jumped_and_before(&units, later);
                for (what, spec) in [
                    ("encoded", encoded(ts(MPEG2, AAC), false)),
                    ("copied", copied(ts(MPEG2, AC3))),
                ] {
                    let found =
                        against_what_came_before(&engine, &spec, (&jumped, &before), true, 0);
                    let found = found.into_iter();
                    wrong.extend(found.map(|why| format!("{way}, {what}, {later}: {why}")));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    });
}

#[test]
fn a_live_input_that_goes_silent_after_the_jump_does_not_hold_the_session() {
    cibucan::testing::within(600, || {
        let units = source(1);
        let (_, before) = jumped_and_before(&units, 0);
        // A second of pictures from over the jump and no sound from there, on an input that does not end.
        let sent = jump_sent(&units);
        let some: Vec<Unit> = units
            .iter()
            .filter(|unit| unit.dts < sent + if unit.pid == VIDEO_PID { SECOND } else { 0 })
            .cloned()
            .collect();
        let jumped = jumping(&some, BEGINS, -60 * SECOND, 0);
        let mut wrong = Vec::new();
        for way in ["library", "worker"] {
            let engine = engine(way, |_| {});
            for (what, spec) in kept() {
                // The last packet of sound has none after it to say it is whole; made into AAC, it is two.
                let short = if what.starts_with("copied") { 1 } else { 2 };
                let found =
                    against_what_came_before(&engine, &spec, (&jumped, &before), false, short);
                let found = found.into_iter();
                wrong.extend(found.map(|why| format!("{way}, {what}: {why}")));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    });
}

#[test]
fn a_reader_slow_to_take_what_came_before_the_jump_still_has_all_of_it() {
    cibucan::testing::within(600, || {
        // Pictures that take bits, encoded at a high rate: far more than a session holds for its reader.
        let mut units = broadcast::pictures(broadcast::Pictures {
            under: broadcast::Under::Grain,
            ..broadcast::Pictures::mpeg2(0, PICTURES)
        });
        units.extend(broadcast::sound("ac3", broadcast::SOUND_PID, 0, PICTURES));
        let (jumped, before) = jumped_and_before(&units, 0);
        let mut spec = encoded(ts(MPEG2, AAC), false);
        spec.limits.set(MAX_RATE_KBPS, 40_000);
        for way in ["library", "worker"] {
            let engine = engine(way, |_| {});
            let (whole, _) = made_by(&engine, spec.clone(), &before).expect("made");
            assert!(whole.len() > 5 << 20, "{way}: {} bytes", whole.len());
            let (made, why) = stopped_by(&engine, spec.clone(), &jumped, true, Some(whole.len()));
            let why = why.expect("stopped");
            assert!(error::is_clock_went_back(&why), "{way}: {why:?}");
            assert_eq!(had(&made), had(&whole), "{way}");
        }
    });
}

struct Fed(Vec<Piece>);

impl Feed for Fed {
    fn feed(&mut self, out: &mut Slots, _waker: &Waker) -> Result<bool, ProviderError> {
        while let Some(unit) = self.0.pop() {
            if let Err(unit) = out.put(unit) {
                self.0.push(unit);
                break;
            }
        }
        Ok(!self.0.is_empty())
    }
}

/// A reader slower than what it reads is made, so that some of it waits when the step stops.
struct Taken(Arc<Mutex<Vec<u8>>>);

impl Drain for Taken {
    fn take(&mut self, _output: u32, unit: Piece) -> Result<(), Gone> {
        std::thread::sleep(core::time::Duration::from_millis(20));
        let bytes = unit.bytes(0).unwrap_or_default();
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(())
    }
}

#[test]
fn a_step_says_by_a_code_that_a_kept_clock_went_back() {
    cibucan::testing::within(600, || {
        let (input, before) = jumped_and_before(&source(1), 0);
        for mode in ["library", "worker"] {
            let step = FfmpegStep::try_from(FfmpegConfig {
                mode: Some(mode.to_string()),
                worker: Some(env!("CARGO_BIN_EXE_cibucan-ffmpeg-worker").to_string()),
                hardware: "off".to_string(),
                ..FfmpegConfig::default()
            })
            .expect("a mode this build has");
            let abilities = step.converter().abilities().expect("abilities").abilities;
            let spec = encoded(ts(MPEG2, AAC), true);
            let (_, whole) = made_by(&engine(mode, |_| {}), spec.clone(), &before).expect("made");
            let ability = ability_for(&abilities, &spec).expect("an ability");
            let at = abilities.iter().position(|one| core::ptr::eq(one, ability));
            let waker = Waker::new();
            let open = edges::open_of(at.expect("its place"), &spec);
            let run = step.open(open, waker.signal()).expect("opened");
            let mut chain = Chain::new(Options::default());
            let units = input.chunks(64 * 1024).rev();
            let units = units.map(|chunk| unit_of_vec(chunk.to_vec())).collect();
            let fed = chain.feed(Box::new(Fed(units)));
            let source = |stage, at| Source { stage, at };
            let stage = chain.stage(run, vec![source(None, fed)], waker);
            let taken = Arc::new(Mutex::new(Vec::new()));
            chain.drain(
                source(Some(stage), 0),
                Box::new(Taken(Arc::clone(&taken))),
                0,
            );
            match chain.start().expect("started").wait() {
                Ended::Failed { error, .. } => {
                    assert!(error::is_clock_went_back(&error), "{mode}: {error:?}");
                }
                other => panic!("{mode}: {other:?}"),
            }
            let made = broadcast::read(&taken.lock().unwrap()).expect("read");
            let numbers =
                |read: &Read| read.seen.iter().map(|seen| seen.number).collect::<Vec<_>>();
            assert_eq!(numbers(&made), numbers(&whole), "{mode}");
        }
    });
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
