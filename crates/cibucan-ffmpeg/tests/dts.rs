//! DTS is decoded by a decoder of another name than the codec's (`dca`).

#![cfg(feature = "library")]

#[path = "support/broadcast.rs"]
mod broadcast;
#[path = "support/runs.rs"]
mod runs;

use cibucan_media::formats::codec::{AAC, DTS, MPEG2};

use crate::runs::{engine, made_by, mapped, not_run, spec, ts, ways};

#[test]
fn a_dts_sound_is_decoded_and_converted() {
    if broadcast::encoder_of(&["dca"]).is_none() {
        not_run("DTS: there is no dca encoder here to make the input with");
        return;
    }
    let mut units = broadcast::pictures(broadcast::Pictures::mpeg2(0, 90));
    units.extend(broadcast::sound("dca", broadcast::SOUND_PID, 0, 90));
    let map = mapped(broadcast::MPEG2_TYPE, broadcast::DTS_TYPE);
    let input = broadcast::transport(&[(0, map)], &units);
    let sent = broadcast::read(&input).expect("as made");
    assert_eq!(sent.sounds[0].codec, "dts", "as made");
    for way in ways() {
        let engine = engine(way, |_| {});
        let asked = spec(ts(MPEG2, DTS), ts(MPEG2, AAC));
        let (_, read) = made_by(&engine, asked, &input).expect("converted");
        let sound = &read.sounds[0];
        assert_eq!(sound.codec, "aac", "{way}");
        let long = sound.times_ms.last().expect("sound") - sound.times_ms[0];
        assert!(long > 2_800.0, "{way}: {long:.0} ms of sound");
    }
}
