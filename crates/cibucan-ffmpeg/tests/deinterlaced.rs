//! The pictures of a broadcast that are marked interlaced are made progressive when they are encoded again, whatever
//! is said of the broadcast, and no other is changed. MPEG-2 said not to be interlaced is `fields.rs`'s.

#![cfg(feature = "library")]

#[path = "support/broadcast.rs"]
mod broadcast;
#[path = "support/runs.rs"]
mod runs;

use cibucan_media::formats::codec::MPEG2;
use cibucan_media::limits::MAX_HEIGHT;

use crate::runs::{
    H264_ENCODERS, engine, into_codec, made_by, made_codecs, made_hevc, mapped, stream, ways,
    with_sound,
};

#[test]
fn an_interlaced_picture_is_made_progressive_whatever_is_said_of_the_input() {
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
        let made = made_codecs(way, H264_ENCODERS);
        for codec in made.into_iter().chain(made_hevc(way)) {
            for (size, height) in [("", None), (", smaller", Some(240))] {
                for interlaced in [Some(true), None, Some(false)] {
                    if codec == MPEG2 && interlaced == Some(false) {
                        continue;
                    }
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

#[test]
fn of_a_stream_that_mixes_both_only_the_marked_pictures_are_changed() {
    // The same picture throughout: only the mark is another from the thirtieth on.
    let half = |interlaced, from, to| {
        broadcast::pictures(broadcast::Pictures {
            interlaced,
            under: broadcast::Under::Swapped,
            ..broadcast::Pictures::mpeg2(from, to)
        })
    };
    let mut units = half(true, 0, 30);
    units.extend(half(false, 30, 60));
    units.extend(broadcast::sound("ac3", broadcast::SOUND_PID, 0, 60));
    let listed = mapped(broadcast::MPEG2_TYPE, broadcast::AC3_TYPE);
    let input = broadcast::transport(&[(0, listed)], &units);
    let sent = broadcast::read(&input).expect("as made");
    for seen in &sent.seen {
        assert_eq!(seen.interlaced, seen.number < 30, "as made: {seen:?}");
        assert!(seen.combed > 100.0, "as made: {seen:?}");
    }

    let mut wrong = Vec::new();
    for way in ways() {
        let engine = engine(way, |_| {});
        let made = made_codecs(way, H264_ENCODERS);
        for codec in made.into_iter().chain(made_hevc(way)) {
            for (said, asked) in [
                (Some(true), None),
                (None, None),
                (Some(false), None),
                (Some(false), Some(true)),
            ] {
                if codec == MPEG2 && (said, asked) == (Some(false), None) {
                    continue;
                }
                let what = format!("{way}: into {codec}, said {said:?}, asked {asked:?}");
                let mut spec = into_codec(MPEG2, codec);
                stream(&mut spec).input.interlaced = said;
                stream(&mut spec).deinterlace = asked;
                match made_by(&engine, spec, &input) {
                    Err(why) => wrong.push(format!("{what}: {why}")),
                    Ok((_, read)) => {
                        if read.seen.len() < 55 {
                            wrong.push(format!("{what}: {} pictures", read.seen.len()));
                        }
                        let other = read.seen.iter().find(|seen| {
                            seen.interlaced || (seen.combed > 100.0) != (seen.number >= 30)
                        });
                        wrong.extend(other.map(|seen| format!("{what}: {seen:?}")));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
