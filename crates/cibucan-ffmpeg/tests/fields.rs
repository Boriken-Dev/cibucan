//! A broadcast asked for with `deinterlace` false, and one in MPEG-2 said not to be interlaced, keeps what its
//! pictures are: the fields are scaled separately and encoded in their original order. The command marks every picture
//! or none, so it writes whole pictures for an input said not to be interlaced.

#![cfg(feature = "library")]

#[path = "support/broadcast.rs"]
mod broadcast;
#[path = "support/runs.rs"]
mod runs;

use cibucan_media::Spec;
use cibucan_media::formats::codec::MPEG2;
use cibucan_media::limits::MAX_HEIGHT;

use crate::runs::{X264, engine, into_codec, made_by, made_codecs, stream, ways, with_sound};

#[test]
fn a_picture_kept_in_fields_is_scaled_field_by_field() {
    let input = with_sound(broadcast::Pictures {
        interlaced: true,
        ..broadcast::Pictures::mpeg2(0, 60)
    });
    let sent = broadcast::read(&input).expect("as made");
    assert!(sent.seen.iter().all(|seen| seen.interlaced), "as made");
    let shaded = with_sound(broadcast::Pictures {
        interlaced: true,
        under: broadcast::Under::Shades,
        ..broadcast::Pictures::mpeg2(0, 60)
    });

    let mut wrong = Vec::new();
    for way in ways() {
        let engine = engine(way, |_| {});
        for codec in made_codecs(way, X264) {
            let in_fields = |said, asked, height: Option<u64>| -> Spec {
                let mut spec = into_codec(MPEG2, codec);
                stream(&mut spec).input.interlaced = said;
                stream(&mut spec).deinterlace = asked;
                if let Some(height) = height {
                    spec.limits.set(MAX_HEIGHT, height);
                }
                spec
            };
            let mut cases = vec![
                (Some(true), Some(false), None),
                (None, Some(false), None),
                (None, Some(false), Some(240)),
            ];
            if way != "command" {
                cases.push((Some(false), Some(false), None));
                if codec == MPEG2 {
                    cases.push((Some(false), None, None));
                }
            }
            for (said, asked, height) in cases {
                let what = format!(
                    "{way}: into {codec} of {height:?} lines, said {said:?}, asked {asked:?}"
                );
                match made_by(&engine, in_fields(said, asked, height), &input) {
                    Err(why) => wrong.push(format!("{what}: {why}")),
                    Ok((_, read)) => {
                        let marked = read.seen.iter().filter(|seen| seen.interlaced).count();
                        if marked != read.seen.len() || read.seen.len() < 55 {
                            wrong.push(format!(
                                "{what}: {marked} of {} pictures marked interlaced",
                                read.seen.len()
                            ));
                        }
                        let order =
                            |seen: &broadcast::Seen| seen.top_first == sent.seen[0].top_first;
                        if marked > 0 && !read.seen.iter().all(order) {
                            wrong.push(format!("{what}: the order of the fields is lost"));
                        }
                    }
                }
            }
            // Scaled as one picture, the two fields run into each other.
            let what = format!("{way}: into {codec}, its fields scaled");
            match made_by(&engine, in_fields(None, Some(false), Some(240)), &shaded) {
                Err(why) => wrong.push(format!("{what}: {why}")),
                Ok((_, read)) => {
                    let combed = read.seen.iter().map(|seen| seen.combed).sum::<f64>()
                        / read.seen.len() as f64;
                    if combed < 100.0 {
                        wrong.push(format!("{what}: {combed:.0} apart line to line, sent 140"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
