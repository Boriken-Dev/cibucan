//! Broadcasts whose second sound comes and goes, converted as live streams and as ones that end.

// Each test uses its own part of this.
#![allow(dead_code)]

use cibucan_media::formats::codec::MPEG2;
use cibucan_media::limits::MAX_HEIGHT;

use crate::broadcast;
use crate::runs::{QUIET, engine, into_codec, made_by, run, ways};

pub const APPEARS: &str = "appears and disappears";
pub const GOES: &str = "goes and stays gone";
pub const RETURNS: &str = "comes back after eleven seconds";

/// Converts broadcasts whose second sound comes and goes, in the cases `tried` picks by the way, the tracks kept and
/// what the sound does.
pub fn second_sound(tried: impl Fn(&str, &str, &str) -> bool) {
    use broadcast::{AC3_TYPE, MPEG2_TYPE, SECOND_PID, SOUND_PID, VIDEO_PID};

    // Sixteen seconds, and longer than ten of them without the second.
    const WHOLE: i64 = 480;
    let at = |picture: i64| broadcast::BEGINS_90K + picture * broadcast::PICTURE_90K;
    let one = vec![
        broadcast::listed(VIDEO_PID, MPEG2_TYPE),
        broadcast::named(SOUND_PID, AC3_TYPE, "eng"),
    ];
    let mut two = one.clone();
    two.push(broadcast::named(SECOND_PID, AC3_TYPE, "spa"));
    let mut units = broadcast::pictures(broadcast::Pictures {
        width: 176,
        height: 144,
        ..broadcast::Pictures::mpeg2(0, WHOLE)
    });
    units.extend(broadcast::sound("ac3", SOUND_PID, 0, WHOLE));
    let second = |spans: &[(i64, i64)]| {
        let mut units = units.clone();
        for (from, to) in spans {
            units.extend(broadcast::sound("ac3", SECOND_PID, *from, *to));
        }
        units
    };
    let broadcasts = [
        (
            APPEARS,
            broadcast::transport(
                &[
                    (0, one.clone()),
                    (at(90), two.clone()),
                    (at(180), one.clone()),
                ],
                &second(&[(90, 180)]),
            ),
        ),
        (
            GOES,
            broadcast::transport(
                &[(0, two.clone()), (at(90), one.clone())],
                &second(&[(0, 90)]),
            ),
        ),
        (
            RETURNS,
            broadcast::transport(
                &[
                    (0, two.clone()),
                    (at(90), one.clone()),
                    (at(420), two.clone()),
                ],
                &second(&[(0, 90), (420, WHOLE)]),
            ),
        ),
    ];

    let mut wrong = Vec::new();
    for way in ways() {
        for every in ["first", "all"] {
            let engine = engine(way, |config| config.sound_tracks = every.to_string());
            let picked = broadcasts
                .iter()
                .filter(|(what, _)| tried(way, every, what));
            for (name, input) in picked {
                let what = format!("{way}, sound_tracks {every}: a second sound {name}");
                let mut spec = into_codec(MPEG2, MPEG2);
                spec.limits.set(MAX_HEIGHT, 144);
                // As a live stream, which has not ended.
                let live = run(&engine, spec.clone(), input, false, QUIET)
                    .and_then(|made| broadcast::read(&made));
                match live {
                    Err(why) => wrong.push(format!("{what}: live: {why}")),
                    Ok(read) => {
                        let shown = read.seen.iter().map(|seen| seen.number).max();
                        let so_far = shown.unwrap_or_default();
                        if so_far < WHOLE - 90 {
                            wrong.push(format!(
                                "{what}: held back: picture {so_far} of {WHOLE} had come"
                            ));
                        }
                    }
                }
                let read = match made_by(&engine, spec, input) {
                    Ok((_, read)) => read,
                    Err(why) => {
                        wrong.push(format!("{what}: {why}"));
                        continue;
                    }
                };
                let video = &read.video.as_ref().expect("a picture").times_ms;
                let first = &read.sounds[0];
                assert_eq!(first.language.as_deref(), Some("eng"), "{what}");
                let good = read.seen.iter().filter(|seen| seen.off < 12.0).count();
                if (good as i64) < WHOLE - 5 {
                    wrong.push(format!("{what}: {good} of {WHOLE} pictures"));
                }
                // The one that was away is back where the others are.
                if every == "all" && *name == RETURNS {
                    let last = |times: &[f64]| times.iter().copied().fold(f64::MIN, f64::max);
                    let off = read
                        .sounds
                        .get(1)
                        .map(|second| last(&second.times_ms) - last(&first.times_ms));
                    if !off.is_some_and(|off| off.abs() < 200.0) {
                        wrong.push(format!(
                            "{what}: the second sound ends {off:?} ms from the first"
                        ));
                    }
                }
                for (of, times) in [("picture", video), ("first sound", &first.times_ms)] {
                    let gap = broadcast::longest_gap(times);
                    let long = times.iter().copied().fold(f64::MIN, f64::max)
                        - times.iter().copied().fold(f64::MAX, f64::min);
                    if gap > 100.0 || !(15_700.0..16_400.0).contains(&long) {
                        wrong.push(format!(
                            "{what}: {of} is {long:.0} ms long, with a gap of {gap:.0} ms"
                        ));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
