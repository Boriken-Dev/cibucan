//! An MP4 whose pictures are shown by offsets below zero, which FFmpeg's reader of MP4 does not place where the
//! boxes do.

#![cfg(feature = "library")]

#[path = "support/mp4.rs"]
mod boxes;
#[path = "support/broadcast.rs"]
mod broadcast;
#[path = "support/runs.rs"]
mod runs;

use cibucan_media::formats::codec::{MP2, MPEG2};
use cibucan_media::limits::MAX_HEIGHT;

use crate::boxes::{off_the_sound, sample_runs, shown_by_the_boxes};
use crate::runs::{engine, made_by, mp4, spec, ts, ways};

#[test]
#[ignore = "FFmpeg's MP4 reader shows pictures late by the depth of their reordering"]
fn an_mp4_shown_before_it_is_decoded_by_its_offsets_keeps_step_with_its_sound() {
    let pictures = broadcast::Pictures::mpeg2(0, 90);
    let input = broadcast::mp4_with_negative_offsets(pictures);
    // By its own boxes the input's first picture and sound are in step.
    let apart = shown_by_the_boxes(&input.bytes, 1) - shown_by_the_boxes(&input.bytes, 2);
    let sent = (broadcast::BEGINS_90K - input.heard) as f64 / 90.0;
    assert!(
        (apart - sent).abs() < 5.0,
        "as made: {apart} ms, sent {sent}"
    );
    let runs = sample_runs(&input.bytes);
    assert!(
        runs.iter()
            .any(|(version, least)| *version == 1 && *least < 0),
        "as made: {runs:?}"
    );
    let mut wrong = Vec::new();
    for way in ways() {
        let engine = engine(way, |_| {});
        let handed_on = spec(mp4(MPEG2, MP2), ts(MPEG2, MP2));
        let mut encoded = handed_on.clone();
        encoded.limits.set(MAX_HEIGHT, u64::from(broadcast::HEIGHT));
        for (what, spec) in [("handed on", handed_on), ("encoded", encoded)] {
            let what = format!("{way}: {what}");
            match made_by(&engine, spec, &input.bytes) {
                Err(why) => wrong.push(format!("{what}: {why}")),
                Ok((_, read)) => {
                    let off = off_the_sound(&read, input.heard);
                    if off.abs() > 25.0 {
                        wrong.push(format!("{what}: picture {off:.0} ms off its sound"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
