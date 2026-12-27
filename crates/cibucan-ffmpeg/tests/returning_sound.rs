//! A sound back after longer than a clock's jump is taken to be is placed where the others are.

#![cfg(feature = "library")]

#[path = "support/broadcast.rs"]
mod broadcast;
#[path = "support/runs.rs"]
mod runs;
#[path = "support/second.rs"]
mod second;

use crate::second::{RETURNS, second_sound};

/// The `ffmpeg` program takes a stream that returns after ten seconds for a jump of the input's clock, where it
/// keeps that stream.
fn taken_for_a_jump(way: &str, every: &str, what: &str) -> bool {
    way == "command" && every == "all" && what == RETURNS
}

#[test]
fn a_sound_back_after_eleven_seconds_is_placed_with_the_others() {
    second_sound(|way, every, what| what == RETURNS && !taken_for_a_jump(way, every, what));
}

#[test]
#[ignore = "ffmpeg takes a stream back after ten seconds for a jump of the input's clock"]
fn a_sound_back_after_ten_seconds_loses_no_picture_by_the_command() {
    second_sound(taken_for_a_jump);
}
