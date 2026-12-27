//! A broadcast that changes half way through, and what of the second half a conversion still gives.

// Each test uses its own part of this.
#![allow(dead_code)]

use alloc::collections::BTreeSet;

use cibucan_media::formats::codec::{AAC, MPEG2};

use crate::broadcast;
use crate::runs::{H264_ENCODERS, engine, into_codec, made_by, made_codecs, mp4, ways};

/// Pictures before and after a change, in [`followed`].
pub const HALF: i64 = 90;

/// Converts `input`, six seconds that change half way through, and says what of the second half did not come out.
/// A transport stream says a new size as it goes; an MP4 says its picture once, at the start.
pub fn followed(what: &str, input: &[u8]) -> Vec<String> {
    let mut wrong = Vec::new();
    for way in ways() {
        let engine = engine(way, |_| {});
        for codec in made_codecs(way, H264_ENCODERS) {
            for container in ["a transport stream", "MP4"] {
                let what = format!("{way}: {what} into {codec} in {container}");
                let mut spec = into_codec(MPEG2, codec);
                if container == "MP4" {
                    spec.to = mp4(codec, AAC);
                }
                let read = match made_by(&engine, spec, input) {
                    Ok((_, read)) => read,
                    Err(why) => {
                        wrong.push(format!("{what}: {why}"));
                        continue;
                    }
                };
                let video = read.video.as_ref().expect("a picture");
                assert_eq!(video.codec, codec, "{what}");
                assert_eq!(read.sounds.len(), 1, "{what}");
                assert_eq!(read.sounds[0].codec, "aac", "{what}");
                let size = |seen: &broadcast::Seen| (seen.width, seen.height);
                let first = read.seen.first().map(size);
                if container == "MP4" && read.seen.iter().any(|seen| Some(size(seen)) != first) {
                    wrong.push(format!("{what}: the output changes its size"));
                }
                // The numbers written into the pictures after the change.
                let later = read.seen.iter().map(|seen| seen.number);
                let later = later.filter(|number| (HALF + 15..2 * HALF).contains(number));
                let good = later.collect::<BTreeSet<_>>().len();
                if good < 70 {
                    wrong.push(format!("{what}: {good} of 75 pictures after the change"));
                }
                // And the sound to the end, six seconds after it began.
                let sound = &read.sounds[0].times_ms;
                let long = sound.last().expect("sound") - sound[0];
                let gap = broadcast::longest_gap(sound);
                if long < 5_700.0 || gap > 150.0 {
                    wrong.push(format!(
                        "{what}: sound for {long:.0} ms, a gap of {gap:.0} ms"
                    ));
                }
            }
        }
    }
    wrong
}
