//! A broadcast joined where its group of pictures builds on the one before.

#![cfg(feature = "library")]

#[path = "support/broadcast.rs"]
mod broadcast;
#[path = "support/runs.rs"]
mod runs;

use cibucan_media::formats::codec::{AC3, H264, MPEG2};

use crate::runs::{
    H264_ENCODERS, engine, into_codec, made_by, made_codecs, mapped, not_run, ts, ways,
};

#[test]
fn a_broadcast_joined_on_an_open_group_gives_no_picture_it_cannot_make() {
    let mut encoders = vec![("mpeg2video", MPEG2, broadcast::MPEG2_TYPE)];
    if broadcast::encoder_of(&["libx264"]).is_some() {
        encoders.push(("libx264", H264, broadcast::H264_TYPE));
    } else {
        not_run("an open group of H.264: there is no libx264 here to make one with");
    }
    let mut wrong = Vec::new();
    for (encoder, of, kind) in encoders {
        let pictures = broadcast::pictures(broadcast::Pictures {
            encoder,
            ..broadcast::Pictures::mpeg2(0, 90)
        });
        // Joined at the second picture a decoder can begin at.
        let begins = pictures.iter().enumerate().filter(|(_, unit)| unit.key);
        let joined = begins.map(|(index, _)| index).nth(1).expect("a second");
        let first = pictures[joined].clone();
        let before = pictures[joined..]
            .iter()
            .filter(|unit| unit.pts < first.pts);
        assert!(before.count() > 0, "{encoder}: the group is closed");
        let mut units = pictures[joined..].to_vec();
        // Sound is sent nearer to when it is heard than pictures are.
        let number = (first.pts - broadcast::BEGINS_90K) / broadcast::PICTURE_90K;
        let mut sound = broadcast::sound("ac3", broadcast::SOUND_PID, 0, 90);
        sound.retain(|unit| unit.pts >= first.dts - 9_000);
        let heard = sound[0].pts;
        units.extend(sound);
        let input = broadcast::transport(&[(0, mapped(kind, broadcast::AC3_TYPE))], &units);

        for way in ways() {
            let engine = engine(way, |_| {});
            for codec in made_codecs(way, H264_ENCODERS) {
                let what = format!("{way}: {of} into {codec}");
                // The sound is handed on: its times are exactly the input's.
                let mut spec = into_codec(of, codec);
                spec.to = ts(codec, AC3);
                let read = match made_by(&engine, spec, &input) {
                    Ok((_, read)) => read,
                    Err(why) => {
                        wrong.push(format!("{what}: {why}"));
                        continue;
                    }
                };
                let broken: Vec<_> = read.seen.iter().filter(|seen| seen.off >= 12.0).collect();
                if !broken.is_empty() {
                    let which: Vec<i64> = broken.iter().map(|seen| seen.number).collect();
                    wrong.push(format!("{what}: broken pictures {which:?} at {number}"));
                }
                if read.seen.iter().any(|seen| seen.number < number) {
                    wrong.push(format!("{what}: pictures from before {number}"));
                }
                if read.seen.len() < (90 - number) as usize - 3 {
                    wrong.push(format!("{what}: {} pictures", read.seen.len()));
                }
                let video = &read.video.as_ref().expect("a picture").times_ms;
                let early = video.iter().chain(&read.sounds[0].times_ms);
                if early.copied().any(|at| at < 0.0) {
                    wrong.push(format!("{what}: a time before zero"));
                }
                // Picture and sound are as far apart as they were sent.
                for seen in read.seen.iter().filter(|seen| seen.off < 12.0) {
                    let sent = broadcast::BEGINS_90K + seen.number * broadcast::PICTURE_90K;
                    let apart = seen.at_ms - read.sounds[0].times_ms[0];
                    let was = (sent - heard) as f64 / 90.0;
                    if (apart - was).abs() > 20.0 {
                        wrong.push(format!(
                            "{what}: picture {} is {:.0} ms off its sound",
                            seen.number,
                            apart - was
                        ));
                        break;
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
