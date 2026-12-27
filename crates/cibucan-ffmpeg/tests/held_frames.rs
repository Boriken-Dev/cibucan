//! A conversion holds no more after ten minutes of sound than after one.

#![cfg(all(feature = "library", target_os = "linux"))]

#[path = "support/broadcast.rs"]
mod broadcast;
#[path = "support/runs.rs"]
mod runs;

use cibucan_media::formats::codec::{AAC, AC3};
use cibucan_media::formats::tag_of;

use crate::runs::{QUIET, engine, run, spec};

/// What this process holds in memory, in bytes.
fn held() -> u64 {
    let said = std::fs::read_to_string("/proc/self/statm").expect("what the system says");
    let pages = said.split(' ').nth(1).and_then(|pages| pages.parse().ok());
    let pages: u64 = pages.expect("a count of pages");
    pages * 4096
}

#[test]
fn sound_that_is_encoded_leaves_nothing_behind() {
    const MINUTE: i64 = 60 * 30_000 / 1001;
    let map = vec![broadcast::listed(broadcast::SOUND_PID, broadcast::AC3_TYPE)];
    let sound = broadcast::sound("ac3", broadcast::SOUND_PID, 0, 10 * MINUTE);
    let short = sound.len() / 10;
    let minute = broadcast::transport(&[(0, map.clone())], &sound[..short]);
    let whole = broadcast::transport(&[(0, map)], &sound);
    let only = |codec: &str| format!("video/mp2t; codecs=\"{}\"", tag_of(codec));

    let engine = engine("library", |_| {});
    let made = run(&engine, spec(only(AC3), only(AAC)), &minute, true, QUIET);
    assert!(made.expect("a minute is converted").len() > 100_000);
    let before = held();
    let made = run(&engine, spec(only(AC3), only(AAC)), &whole, true, QUIET);
    assert!(made.expect("ten minutes are converted").len() > 1_000_000);
    let more = held().saturating_sub(before) >> 20;
    assert!(more < 40, "{more} MB more than after a minute");
}
