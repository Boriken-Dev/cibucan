//! A broadcast whose codec changes on the way, which FFmpeg's reader of transport streams does not follow.

#![cfg(feature = "library")]

extern crate alloc;

#[path = "support/broadcast.rs"]
mod broadcast;
#[path = "support/changes.rs"]
mod changes;
#[path = "support/runs.rs"]
mod runs;

use crate::changes::{HALF, followed};
use crate::runs::{H264_ENCODERS, mapped, not_run};

#[test]
#[ignore = "FFmpeg's demuxer keeps the codec a PID was first listed with"]
fn a_codec_that_changes_on_the_way_is_converted_on_into_one_codec() {
    use broadcast::{AC3_TYPE, H264_TYPE, MP2_TYPE, MPEG2_TYPE, SOUND_PID};

    let at = |picture: i64| broadcast::BEGINS_90K + picture * broadcast::PICTURE_90K;
    // Each change, with when the program map begins to say so.
    let mut changes = Vec::new();
    if let Some(encoder) = broadcast::encoder_of(H264_ENCODERS) {
        let mut units = broadcast::pictures(broadcast::Pictures::mpeg2(0, HALF));
        let second = broadcast::pictures(broadcast::Pictures {
            encoder,
            between: 0,
            ..broadcast::Pictures::mpeg2(HALF, 2 * HALF)
        });
        let from = second[0].dts;
        units.extend(second);
        units.extend(broadcast::sound("ac3", SOUND_PID, 0, 2 * HALF));
        let maps = [
            (0, mapped(MPEG2_TYPE, AC3_TYPE)),
            (from, mapped(H264_TYPE, AC3_TYPE)),
        ];
        changes.push(("the picture's codec", broadcast::transport(&maps, &units)));
    } else {
        not_run("a change of picture codec: there is no H.264 encoder here to make it with");
    }
    let mut units = broadcast::pictures(broadcast::Pictures::mpeg2(0, 2 * HALF));
    units.extend(broadcast::sound("ac3", SOUND_PID, 0, HALF));
    units.extend(broadcast::sound("mp2", SOUND_PID, HALF, 2 * HALF));
    let maps = [
        (0, mapped(MPEG2_TYPE, AC3_TYPE)),
        (at(HALF), mapped(MPEG2_TYPE, MP2_TYPE)),
    ];
    changes.push(("the sound's codec", broadcast::transport(&maps, &units)));

    let wrong: Vec<String> = changes
        .iter()
        .flat_map(|(what, input)| followed(what, input))
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}
