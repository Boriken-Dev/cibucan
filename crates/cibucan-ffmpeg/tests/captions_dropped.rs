//! A frame rate limit drops pictures, and what their captions said is still said.

#![cfg(feature = "library")]

extern crate alloc;

#[path = "support/broadcast.rs"]
mod broadcast;
#[path = "support/captions.rs"]
mod captioned;
#[path = "support/runs.rs"]
mod runs;

use cibucan_media::limits::MAX_FRAME_RATE;

use crate::captioned::{captioned_broadcast, read_back};
use crate::runs::{smaller, ways};

/// Converts a captioned broadcast to fewer pictures a second each of `ways`.
fn fewer_pictures(ways: &[&str]) {
    let slower = |codec: &str| {
        let mut spec = smaller(codec);
        spec.limits.set(MAX_FRAME_RATE, 25_000);
        spec
    };
    let wrong = read_back(ways, &[("slower", &slower, captioned_broadcast(false))]);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn captions_come_out_whole_at_fewer_pictures_a_second() {
    let mut ways = ways();
    ways.retain(|way| *way != "command");
    fewer_pictures(&ways);
}

#[test]
#[ignore = "the ffmpeg program drops a picture's captions with the picture"]
fn captions_come_out_whole_at_fewer_pictures_a_second_by_the_command() {
    let mut ways = ways();
    ways.retain(|way| *way == "command");
    fewer_pictures(&ways);
}
