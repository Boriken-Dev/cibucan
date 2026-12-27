//! A picture handed on into MP4, sent out of the order it is shown in, keeps step with the sound.

#![cfg(feature = "library")]

#[path = "support/mp4.rs"]
mod boxes;
#[path = "support/broadcast.rs"]
mod broadcast;
#[path = "support/runs.rs"]
mod runs;

use cibucan_media::formats::codec::{AAC, AC3, H264, MPEG2};

use crate::boxes::{off_the_sound, sample_runs};
use crate::runs::{engine, made_by, mapped, mp4, not_run, spec, stream, ts, ways};

#[test]
fn pictures_sent_out_of_order_are_written_into_mp4_in_step_with_the_sound() {
    let mut encoders = vec![("mpeg2video", MPEG2, broadcast::MPEG2_TYPE)];
    if broadcast::encoder_of(&["libx264"]).is_some() {
        encoders.push(("libx264", H264, broadcast::H264_TYPE));
    } else {
        not_run("H.264 handed on: there is no libx264 here to make B pictures with");
    }
    let mut wrong = Vec::new();
    for (encoder, of, kind) in encoders {
        let mut units = broadcast::pictures(broadcast::Pictures {
            encoder,
            ..broadcast::Pictures::mpeg2(0, 90)
        });
        assert!(units.iter().any(|unit| unit.pts != unit.dts), "B pictures");
        let sound = broadcast::sound("ac3", broadcast::SOUND_PID, 0, 90);
        let heard = sound[0].pts;
        units.extend(sound);
        let input = broadcast::transport(&[(0, mapped(kind, broadcast::AC3_TYPE))], &units);
        for way in ways() {
            let engine = engine(way, |_| {});
            let handed_on = spec(ts(of, AC3), mp4(of, AC3));
            let sound_converted = spec(ts(of, AC3), mp4(of, AAC));
            let mut on_the_clock = handed_on.clone();
            stream(&mut on_the_clock).keep_clock = Some(true);
            for (what, spec) in [
                ("handed on", handed_on),
                ("handed on, its sound converted", sound_converted),
                ("handed on, on the clock", on_the_clock),
            ] {
                let what = format!("{way}: {of} {what}");
                let (made, read) = match made_by(&engine, spec, &input) {
                    Ok(made) => made,
                    Err(why) => {
                        wrong.push(format!("{what}: {why}"));
                        continue;
                    }
                };
                let runs = sample_runs(&made);
                assert!(!runs.is_empty(), "{what}");
                if runs.iter().any(|(_, least)| *least < 0) {
                    wrong.push(format!("{what}: offsets below zero: {runs:?}"));
                }
                if read.seen.len() < 85 {
                    wrong.push(format!("{what}: {} pictures", read.seen.len()));
                }
                let off = off_the_sound(&read, heard);
                if off.abs() > 25.0 {
                    wrong.push(format!("{what}: picture {off:.0} ms off its sound"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
