//! A broadcast said to be interlaced, or one nothing is said of, is deinterlaced when it is encoded again.

#![cfg(feature = "library")]

#[path = "support/broadcast.rs"]
mod broadcast;
#[path = "support/runs.rs"]
mod runs;

use cibucan_media::formats::codec::MPEG2;
use cibucan_media::limits::MAX_HEIGHT;

use crate::runs::{
    H264_ENCODERS, engine, into_codec, made_by, made_codecs, stream, ways, with_sound,
};

#[test]
fn an_interlaced_picture_nothing_is_said_of_is_deinterlaced_when_encoded_again() {
    let input = with_sound(broadcast::Pictures {
        interlaced: true,
        ..broadcast::Pictures::mpeg2(0, 60)
    });
    let sent = broadcast::read(&input).expect("as made");
    assert!(sent.seen.iter().all(|seen| seen.interlaced), "as made");
    let combed = |read: &broadcast::Read| {
        read.seen.iter().map(|seen| seen.combed).sum::<f64>() / read.seen.len() as f64
    };

    let mut wrong = Vec::new();
    for way in ways() {
        let engine = engine(way, |_| {});
        for codec in made_codecs(way, H264_ENCODERS) {
            for (size, height) in [("", None), (", smaller", Some(240))] {
                for interlaced in [Some(true), None] {
                    let what = format!("{way}: into {codec}{size}, said {interlaced:?}");
                    let mut spec = into_codec(MPEG2, codec);
                    stream(&mut spec).input.interlaced = interlaced;
                    if let Some(height) = height {
                        spec.limits.set(MAX_HEIGHT, height);
                    }
                    match made_by(&engine, spec, &input) {
                        Err(why) => wrong.push(format!("{what}: {why}")),
                        Ok((_, read)) => {
                            let marked = read.seen.iter().filter(|seen| seen.interlaced).count();
                            if marked != 0 || combed(&read) > combed(&sent) * 0.75 {
                                wrong.push(format!(
                                    "{what}: {marked} marked interlaced, combed {:.2} of {:.2}",
                                    combed(&read),
                                    combed(&sent)
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
