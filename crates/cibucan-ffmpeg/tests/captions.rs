//! A broadcast's captions are in what is made of it, with every picture encoded again.

#![cfg(feature = "library")]

extern crate alloc;

#[path = "support/broadcast.rs"]
mod broadcast;
#[path = "support/captions.rs"]
mod captioned;
#[path = "support/runs.rs"]
mod runs;

use crate::captioned::{captioned_broadcast, read_back};
use crate::runs::{smaller, stream, ways};

#[test]
fn captions_come_out_of_a_converted_broadcast_as_they_were_put_in() {
    let deinterlaced = |codec: &str| {
        let mut spec = smaller(codec);
        stream(&mut spec).deinterlace = Some(true);
        spec
    };
    let wrong = read_back(
        &ways(),
        &[
            ("smaller", &smaller, captioned_broadcast(false)),
            ("deinterlaced", &deinterlaced, captioned_broadcast(true)),
        ],
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}
