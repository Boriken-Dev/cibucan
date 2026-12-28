//! A broadcast whose picture changes size on the way is converted on, into containers that can say so and into those
//! that say a size once. A picture whose sides an encoder does not take is brought to sides it takes.

#![cfg(feature = "library")]

extern crate alloc;

#[path = "support/broadcast.rs"]
mod broadcast;
#[path = "support/changes.rs"]
mod changes;
#[path = "support/runs.rs"]
mod runs;

use cibucan_ffmpeg::Ffmpeg;
use cibucan_media::formats::codec::{HEVC, MPEG2};
use cibucan_media::limits::MAX_HEIGHT;

use crate::changes::{HALF, followed};
use crate::runs::{engine, into_codec, made_by, mapped, not_run, program, ways, with_sound};

#[test]
fn a_size_that_changes_on_the_way_is_converted_on() {
    let mut units = broadcast::pictures(broadcast::Pictures::mpeg2(0, HALF));
    units.extend(broadcast::pictures(broadcast::Pictures {
        width: 480,
        height: 360,
        ..broadcast::Pictures::mpeg2(HALF, 2 * HALF)
    }));
    units.extend(broadcast::sound("ac3", broadcast::SOUND_PID, 0, 2 * HALF));
    let map = mapped(broadcast::MPEG2_TYPE, broadcast::AC3_TYPE);
    let input = broadcast::transport(&[(0, map)], &units);
    let wrong = followed("the picture's size", &input);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Whether HEVC made as `way` says is libkvazaar's here: it has that encoder and not the one taken before it.
fn kvazaar(way: &str) -> bool {
    if way == "command" {
        let names = Ffmpeg::new(&program()).encoder_names();
        let names = names.expect("the program says its encoders");
        let has = |wanted: &str| names.iter().any(|name| name == wanted);
        has("libkvazaar") && !has("libx265")
    } else {
        broadcast::encoder_of(&["libx265", "libkvazaar"]) == Some("libkvazaar")
    }
}

/// libkvazaar takes only sides that are multiples of eight, which a picture of 854 by 480 has not, scaled or not.
#[test]
fn a_picture_of_854_by_480_is_converted_by_libkvazaar() {
    let input = with_sound(broadcast::Pictures {
        width: 854,
        height: 480,
        ..broadcast::Pictures::mpeg2(0, 30)
    });
    let mut wrong = Vec::new();
    for way in ways() {
        if !kvazaar(way) {
            not_run(&format!(
                "{way}: a conversion by libkvazaar, which is not what makes HEVC here"
            ));
            continue;
        }
        let engine = engine(way, |_| {});
        for (most_high, size) in [(None, (848, 480)), (Some(240_u64), (424, 240))] {
            let mut spec = into_codec(MPEG2, HEVC);
            if let Some(most_high) = most_high {
                spec.limits.set(MAX_HEIGHT, most_high);
            }
            match made_by(&engine, spec, &input) {
                Err(why) => wrong.push(format!("{way}, {most_high:?}: {why}")),
                Ok((_, read)) => {
                    let made: Vec<(u32, u32)> = read
                        .seen
                        .iter()
                        .map(|seen| (seen.width, seen.height))
                        .collect();
                    if made.is_empty() || made.iter().any(|made| *made != size) {
                        wrong.push(format!("{way}, {most_high:?}: {:?}", made.first()));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
