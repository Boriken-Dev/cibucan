//! A decoder that makes nothing of any packet, a system's own or FFmpeg's, ends with no picture: the conversion says
//! so and does not go on without one.

#![cfg(feature = "library")]

#[path = "support/broadcast.rs"]
mod broadcast;
#[path = "support/runs.rs"]
mod runs;

use core::time::Duration;

use cibucan_media::formats::codec::MPEG2;

use crate::runs::{engine, into_codec, mapped, run, ways};

#[test]
fn a_picture_no_decoder_takes_ends_the_conversion_and_says_so() {
    // Thirty seconds of pictures with the headers that say what they are taken out: each is a packet a decoder is
    // given and makes nothing of.
    const WHOLE: i64 = 900;
    let mut units = broadcast::pictures(broadcast::Pictures {
        width: 176,
        height: 144,
        ..broadcast::Pictures::mpeg2(0, WHOLE)
    });
    for unit in &mut units {
        let found = unit.data.windows(4).position(|code| code == [0, 0, 1, 0]);
        unit.data.drain(..found.expect("a picture's start"));
    }
    units.extend(broadcast::sound("ac3", broadcast::SOUND_PID, 0, WHOLE));
    let map = mapped(broadcast::MPEG2_TYPE, broadcast::AC3_TYPE);
    let input = broadcast::transport(&[(0, map)], &units);

    let mut wrong = Vec::new();
    for way in ways() {
        let engine = engine(way, |config| config.hardware = "automatic".to_string());
        for ends in [false, true] {
            let what = format!("{way}, {}", if ends { "ended" } else { "live" });
            let quiet = Duration::from_secs(15);
            match run(&engine, into_codec(MPEG2, MPEG2), &input, ends, quiet) {
                Err(why) if why.contains("decoded") || way == "command" => {}
                Err(why) => wrong.push(format!("{what}: stopped without saying: {why}")),
                Ok(made) => match broadcast::read(&made) {
                    Ok(read) => wrong.push(format!(
                        "{what}: went on with {} pictures and {} sounds",
                        read.seen.len(),
                        read.sounds.len()
                    )),
                    // The command's own word on what it makes of it.
                    Err(why) if way == "command" => eprintln!("{what}: {why}"),
                    Err(why) => wrong.push(format!("{what}: went on with {why}")),
                },
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
