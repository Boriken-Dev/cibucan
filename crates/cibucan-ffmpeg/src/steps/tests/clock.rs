//! A split places every track's packets on one clock: the input's as it is or kept, counted from the first frame,
//! or begun at a time of the item's.

use alloc::sync::Arc;
use alloc::vec::Vec;
use std::sync::{Condvar, Mutex};

use cibucan::unit::unit_of_vec;
use cibucan_media::forms::PacketDescription;

use super::super::parts::{Part, Reading, Split};
use super::super::rules::Clock;
use super::super::sample::{self, Sample};
use super::library;

/// When a packet is shown and when it is decoded, in milliseconds.
pub(super) type Times = (i64, i64);

/// What a split given `bytes` gives, every track: its description and its packets' times.
pub(super) fn split_all(
    bytes: &[u8],
    reading: Reading,
) -> Result<Vec<(PacketDescription, Vec<Times>)>, String> {
    let woken = Arc::new((Mutex::new(0u64), Condvar::new()));
    let waker = Arc::clone(&woken);
    let mut split = Split::with(
        Arc::new(move || {
            *waker.0.lock().unwrap() += 1;
            waker.1.notify_all();
        }),
        reading,
    )
    .map_err(|why| why.message().to_string())?;
    let mut pending: Vec<_> = bytes
        .chunks(64 * 1024)
        .rev()
        .map(|chunk| unit_of_vec(chunk.to_vec()))
        .collect();
    let mut taken: Vec<(PacketDescription, Vec<Times>)> = Vec::new();
    let mut ended_input = false;
    loop {
        let seen = *woken.0.lock().unwrap();
        while let Some(unit) = pending.pop() {
            if let Some(back) = split
                .put(0, unit)
                .map_err(|why| why.message().to_string())?
            {
                pending.push(back);
                break;
            }
        }
        if pending.is_empty() && !ended_input {
            split.end(0).map_err(|why| why.message().to_string())?;
            ended_input = true;
        }
        split.check().map_err(|why| why.message().to_string())?;
        let outputs = split.outputs();
        while taken.len() < outputs as usize {
            let at = taken.len() as u32;
            let described = split
                .describe(at)
                .and_then(|map| PacketDescription::of(&map));
            taken.push((described.ok_or("a track not described")?, Vec::new()));
        }
        for (at, (described, times)) in taken.iter_mut().enumerate() {
            while let Some(unit) = split
                .take(at as u32)
                .map_err(|why| why.message().to_string())?
            {
                let base = described.time_base;
                let ms = |at: i64| at * 1000 * i64::from(base.num) / i64::from(base.den.max(1));
                times.push((ms(unit.start()), ms(unit.order())));
            }
        }
        if outputs > 0 && (0..outputs).all(|at| split.ended(at)) {
            return Ok(taken);
        }
        let mut now = woken.0.lock().unwrap();
        while *now == seen {
            now = woken
                .1
                .wait_timeout(now, core::time::Duration::from_millis(100))
                .unwrap()
                .0;
            if pending.is_empty() {
                break;
            }
        }
    }
}

/// The earliest time anything of any track is decoded at, in milliseconds: what a clock is counted from when the
/// picture is not placed by when it is shown, which is later where pictures are coded out of order.
fn first_ms(tracks: &[(PacketDescription, Vec<Times>)]) -> i64 {
    tracks
        .iter()
        .filter_map(|(_, times)| times.iter().map(|(_, decoded)| *decoded).min())
        .min()
        .expect("a time")
}

#[test]
fn every_track_is_placed_on_one_clock_the_inputs_counted_or_begun_at_a_time() {
    let stream = sample::make(library(), &Sample::new("video/mp2t", 320, 180)).expect("made");
    let as_is = split_all(&stream, Reading::default()).expect("split");
    let kept = split_all(
        &stream,
        Reading {
            clock: Clock::Kept,
            ..Reading::default()
        },
    )
    .expect("split");
    assert_eq!(first_ms(&as_is), first_ms(&kept));
    let counted = split_all(
        &stream,
        Reading {
            clock: Clock::Counted,
            ..Reading::default()
        },
    )
    .expect("split");
    assert_eq!(first_ms(&counted), 0);
    let begun = split_all(
        &stream,
        Reading {
            clock: Clock::Began(600_000),
            ..Reading::default()
        },
    )
    .expect("split");
    assert_eq!(first_ms(&begun), 600_000);
    // Moved together: each track as far from the others as it was.
    for ((_, before), (_, after)) in as_is.iter().zip(&begun) {
        assert_eq!(before.len(), after.len());
        let moved = 600_000 - first_ms(&as_is);
        for ((old, _), (new, _)) in before.iter().zip(after) {
            assert!(
                (new - old - moved).abs() <= 1,
                "{old} to {new}, not by {moved}"
            );
        }
    }
}
