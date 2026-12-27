//! A broadcast whose picture changes size on the way is converted on, into containers that can say so and into those
//! that say a size once.

#![cfg(feature = "library")]

extern crate alloc;

#[path = "support/broadcast.rs"]
mod broadcast;
#[path = "support/changes.rs"]
mod changes;
#[path = "support/runs.rs"]
mod runs;

use crate::changes::{HALF, followed};
use crate::runs::mapped;

#[test]
fn a_size_that_changes_on_the_way_is_converted_on() {
    let mut units = broadcast::pictures(broadcast::Pictures::mpeg2(0, HALF));
    units.extend(broadcast::pictures(broadcast::Pictures {
        width: 480,
        height: 360,
        ..broadcast::Pictures::mpeg2(HALF, 2 * HALF)
    }));
    units.extend(broadcast::sound("ac3", broadcast::SOUND_PID, 0, 2 * HALF));
    let map = mapped(broadcast::MPEG2_TYPE, broadcast::AC3_TYPE);
    let input = broadcast::transport(&[(0, map)], &units);
    let wrong = followed("the picture's size", &input);
    assert!(wrong.is_empty(), "{wrong:#?}");
}
