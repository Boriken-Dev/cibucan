//! Captions that come faster than the few pictures given can carry them are late by some seconds and no more: the
//! oldest are left out, all the pairs of a picture together.

#![cfg(feature = "library")]

extern crate alloc;

#[path = "support/broadcast.rs"]
mod broadcast;
#[path = "support/captions.rs"]
mod captioned;
#[path = "support/runs.rs"]
mod runs;

use cibucan_media::formats::codec::MPEG2;
use cibucan_media::limits::MAX_FRAME_RATE;

use crate::runs::{X264, engine, into_codec, made_by, made_codecs, mapped, ways};

/// As many pairs as one picture carries.
const PAIRS: usize = 31;

/// The number of the picture whose captions `pair` is of, and its place among them.
fn read_pair([_, first, second]: [u8; 3]) -> (i64, usize) {
    let (number, at) = (i64::from(first & 0x7f), usize::from(second & 0x1f));
    (number * 4 + i64::from(second >> 5 & 3), at)
}

/// What [`read_pair`] reads; no byte is zero.
fn pair(number: i64, at: usize) -> [u8; 3] {
    let low = (number % 4) as u8;
    [0xfe, 0x80 | (number / 4) as u8, 0x80 | low << 5 | at as u8]
}

/// Twelve seconds of a broadcast, each picture with the captions `pairs` makes for its number.
fn broadcast_of(pairs: impl Fn(i64) -> Vec<[u8; 3]>) -> Vec<u8> {
    let mut units = broadcast::pictures(broadcast::Pictures::mpeg2(0, 360));
    for unit in &mut units {
        let shown = (unit.pts - broadcast::BEGINS_90K) / broadcast::PICTURE_90K;
        captioned::captioned(&mut unit.data, &pairs(shown));
    }
    units.extend(broadcast::sound("ac3", broadcast::SOUND_PID, 0, 360));
    let listed = mapped(broadcast::MPEG2_TYPE, broadcast::AC3_TYPE);
    broadcast::transport(&[(0, listed)], &units)
}

#[test]
fn captions_that_outrun_the_pictures_are_late_by_seconds_and_no_more() {
    // As many as a picture carries, of which one in ten is given.
    let input = broadcast_of(|shown| (0..PAIRS).map(|at| pair(shown, at)).collect());

    let mut wrong = Vec::new();
    for way in ways().into_iter().filter(|way| *way != "command") {
        let engine = engine(way, |_| {});
        for codec in made_codecs(way, X264) {
            let mut spec = into_codec(MPEG2, codec);
            spec.limits.set(MAX_FRAME_RATE, 3_000);
            let what = format!("{way}: into {codec}");
            let (made, read) = match made_by(&engine, spec, &input) {
                Ok(made) => made,
                Err(why) => {
                    wrong.push(format!("{what}: {why}"));
                    continue;
                }
            };
            // How many pictures after its own each came, in the order they came.
            let mut late = Vec::new();
            for (when, pairs) in broadcast::carried(&made) {
                let shown = read
                    .seen
                    .iter()
                    .find(|seen| (seen.at_ms - when).abs() < 1.0);
                let shown = shown.expect("a picture of that time").number;
                let of = read_pair(pairs[0]).0;
                let whole: Vec<_> = (0..PAIRS).map(|at| (of, at)).collect();
                if pairs.iter().copied().map(read_pair).collect::<Vec<_>>() != whole {
                    wrong.push(format!("{what}: not the pairs of picture {of} at {when}"));
                }
                late.push((of, shown - of));
            }
            // Nothing is left out before it has waited, and nothing waits much longer than five seconds.
            let waited = late.iter().take(15).map(|(of, _)| *of);
            if late.len() < 30 || !waited.eq(0..15) {
                wrong.push(format!("{what}: left out too soon: {late:?}"));
            }
            if late.iter().any(|(_, late)| *late > 160) {
                wrong.push(format!("{what}: too late: {late:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn padding_takes_no_room_from_captions() {
    // As a broadcast sends them: twenty pairs a picture, whatever is said.
    let input = broadcast_of(|shown| {
        let mut pairs = vec![pair(shown, 0)];
        pairs.resize(20, [0xfa, 0, 0]);
        pairs
    });
    for way in ways().into_iter().filter(|way| *way != "command") {
        let mut spec = into_codec(MPEG2, MPEG2);
        spec.limits.set(MAX_FRAME_RATE, 10_000);
        let made = made_by(&engine(way, |_| {}), spec, &input);
        let (made, _) = made.unwrap_or_else(|why| panic!("{way}: {why}"));
        let carried = broadcast::carried(&made);
        let pairs = carried.iter().flat_map(|(_, pairs)| pairs);
        let valid = pairs.filter(|pair| pair[0] & 0x04 != 0);
        let came: Vec<i64> = valid.map(|pair| read_pair(*pair).0).collect();
        // Those of the last pictures have none after them to go on.
        assert!(came.len() > 350, "{way}: {} of 360 came", came.len());
        assert!(
            came.iter().copied().eq(0..came.len() as i64),
            "{way}: {came:?}"
        );
    }
}
