//! A filter that holds a frame rate, and an encoder, given pictures whose clock jumps.

use alloc::vec::Vec;

use cibucan::guatiao::Map;
use cibucan::model::{Limit, compare};
use cibucan::unit::Unit;
use cibucan_media::forms::{PictureDescription, TimeBase, layout};

use super::super::colour::Colour;
use super::super::parts::{Asked, Encode, Filter, Part};
use super::{pictures, put_said};
use crate::raw;

/// Pictures of a thirtieth of a second each, shown at `times` in milliseconds.
fn shown_at(times: impl Iterator<Item = i64>) -> Vec<Unit> {
    let times: Vec<i64> = times.collect();
    let mut units = pictures(times.len() as i64);
    for (unit, at) in units.iter_mut().zip(times) {
        unit.set_place(at, 33);
        unit.set_order(at);
    }
    units
}

/// What pictures [`shown_at`] some times are.
fn described() -> Map {
    PictureDescription {
        width: 64,
        height: 48,
        layout: layout::YUV420P.to_string(),
        frame_rate: Some(30_000),
        time_base: Some(TimeBase { num: 1, den: 1000 }),
        ..PictureDescription::default()
    }
    .to_map()
}

/// When, in milliseconds, the pictures are shown that a filter holding `rate` gives for those at `times`: the same
/// with a deinterlacer before it, which holds a picture back.
fn given(rate: &Limit, times: impl Iterator<Item = i64>) -> Vec<i64> {
    let times: Vec<i64> = times.collect();
    let progressive = Limit::exactly("interlaced", false);
    let made = given_by(alloc::vec![rate.clone()], &times);
    assert_eq!(
        given_by(alloc::vec![progressive, rate.clone()], &times),
        made
    );
    made
}

fn given_by(holds: Vec<Limit>, times: &[i64]) -> Vec<i64> {
    let mut filter = Filter::new(true, holds, Colour::default());
    filter.described(0, &described()).expect("described");
    let (units, said) = put_said(&mut filter, shown_at(times.iter().copied())).expect("filtered");
    let said = PictureDescription::of(&said.last().expect("described").1).expect("pictures");
    let base = said.time_base.expect("a time base");
    units
        .iter()
        .map(|unit| unit.start() * 1000 * i64::from(base.num) / i64::from(base.den))
        .collect()
}

/// A second of thirty pictures from `begins`.
fn second(begins: i64) -> impl Iterator<Item = i64> {
    (0..30).map(move |number| begins + number * 1000 / 30)
}

#[test]
fn a_rate_limit_gives_no_picture_for_the_time_of_a_jump_either_way() {
    let most = Limit::new("frame_rate", compare::AT_MOST, 10_000_u64);
    let begins = 1_000_000;
    // Six seconds and six hours on, a minute back, and to zero.
    for jumps_to in [begins + 6_000, begins + 21_600_000, begins - 60_000, 0] {
        let times = given(&most, second(begins).chain(second(jumps_to)));
        let (before, after): (Vec<i64>, Vec<i64>) = times
            .iter()
            .partition(|at| (begins..=begins + 1_000).contains(*at));
        assert!((9..=11).contains(&before.len()), "{jumps_to}: {times:?}");
        assert!((9..=11).contains(&after.len()), "{jumps_to}: {times:?}");
        let on_time = |at: &i64| (jumps_to..=jumps_to + 1_000).contains(at);
        assert!(after.iter().all(on_time), "{jumps_to}: {times:?}");
    }
}

#[test]
fn captions_that_wait_when_the_clock_jumps_come_on_the_next_pictures() {
    // Twenty pairs to each of thirty pictures a second, of which ten are given and carry thirty-one at most.
    let captioned = |begins: i64, first: u8| {
        let units = shown_at(second(begins)).into_iter().zip(first..);
        units.map(|(unit, number)| {
            let at = unit.start();
            let mut frame = picture(unit);
            raw::give_captions(&mut frame, &[0xfe, 0x80 | number, 0x81].repeat(20));
            let mut unit = raw::picture_unit(&mut frame).expect("a unit");
            unit.set_place(at, 33);
            unit
        })
    };
    for jumps_to in [1_060_000, 940_000] {
        let holds = alloc::vec![Limit::new("frame_rate", compare::AT_MOST, 10_000_u64)];
        let mut filter = Filter::new(true, holds, Colour::default());
        filter.described(0, &described()).expect("described");
        let units = captioned(1_000_000, 0).chain(captioned(jumps_to, 30));
        let (units, _) = put_said(&mut filter, units.collect()).expect("filtered");
        let carried = units.into_iter().filter_map(|unit| {
            let captions = raw::take_captions(&mut picture(unit))?;
            Some(captions[1] & 0x7f)
        });
        let carried: Vec<u8> = carried.collect();
        assert!(carried.len() >= 19, "{jumps_to}: {carried:?}");
        assert!(
            carried.iter().copied().eq(0..carried.len() as u8),
            "{jumps_to}: {carried:?}"
        );
    }
}

/// The frame of one of [`shown_at`]'s units.
fn picture(unit: Unit) -> ffmpeg_next::frame::Video {
    let format = ffmpeg_next::format::Pixel::YUV420P;
    raw::picture_of(unit, format, 64, 48).expect("a picture")
}

#[test]
fn a_rate_to_be_made_is_made_of_pictures_seconds_apart() {
    let slow = || (0..4).map(|number| number * 3_000);
    let made = given(
        &Limit::new("frame_rate", compare::EXACTLY, 10_000_u64),
        slow(),
    );
    assert!((90..=92).contains(&made.len()), "{made:?}");
    // A limit lowers a rate, and fills nothing.
    let limited = given(
        &Limit::new("frame_rate", compare::AT_MOST, 10_000_u64),
        slow(),
    );
    assert_eq!(limited, [0, 3_000, 6_000, 9_000]);
}

#[test]
fn an_encoder_goes_on_where_the_clock_went_back() {
    let mut encode = Encode::new("mpeg2video", true, Asked::default());
    encode.described(0, &described()).expect("described");
    let times: Vec<i64> = second(1_000_000).chain(second(940_000)).collect();
    let (packets, _) = put_said(&mut encode, shown_at(times.iter().copied())).expect("encoded");
    let mut shown: Vec<i64> = packets.iter().map(Unit::start).collect();
    // Within the pictures of each second they may be sent out of order.
    shown[..30].sort_unstable();
    shown[30..].sort_unstable();
    let off = shown.iter().zip(&times).map(|(at, was)| (at - was).abs());
    assert_eq!(shown.len(), times.len());
    assert!(off.max() <= Some(1), "{shown:?}");
}
