//! One of several sounds that goes quiet or away does not hold the others back.

#![cfg(feature = "library")]

#[path = "support/broadcast.rs"]
mod broadcast;
#[path = "support/runs.rs"]
mod runs;
#[path = "support/second.rs"]
mod second;

use crate::second::{RETURNS, second_sound};

#[test]
fn a_second_sound_that_comes_and_goes_leaves_the_output_playing() {
    second_sound(|_, _, what| what != RETURNS);
}
