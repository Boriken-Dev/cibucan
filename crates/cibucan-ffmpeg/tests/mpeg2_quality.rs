//! Left to itself `mpeg2video` aims at 200 kbit/s for a picture of any size, and quantizes as coarsely as that
//! takes. With no bit rate asked, it is made to a quality each way.

#![cfg(feature = "library")]

#[path = "support/broadcast.rs"]
mod broadcast;
#[path = "support/runs.rs"]
mod runs;

use cibucan_media::formats::codec::MPEG2;

use crate::runs::{engine, made_by, smaller, ways, with_sound};

#[test]
fn mpeg2_with_no_bitrate_asked_is_made_to_a_quality_each_way() {
    let input = with_sound(broadcast::Pictures {
        under: broadcast::Under::Grain,
        ..broadcast::Pictures::mpeg2(0, 60)
    });
    // Smaller, so that the picture is encoded again.
    let spec = smaller(MPEG2);
    let mut wrong = Vec::new();
    for way in ways() {
        let engine = engine(way, |_| {});
        let (made, _) = match made_by(&engine, spec.clone(), &input) {
            Ok(made) => made,
            Err(why) => {
                wrong.push(format!("{way}: {why}"));
                continue;
            }
        };
        let codes = broadcast::coarseness(&made);
        let (least, most) = (codes.iter().min(), codes.iter().max());
        if !matches!((least, most), (Some(4..), Some(..=8))) {
            wrong.push(format!("{way}: slices quantized {least:?} to {most:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
