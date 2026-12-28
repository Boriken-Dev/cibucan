//! The rules the parts follow where a conversion asks them: whose clock the output is on, which pictures begin a
//! stretch a decoder can begin at, how many pictures a second really come, and the bit rate a picture is given when
//! none is asked. Each is a part's behaviour: the clock is `Split`'s, the others `Encode`'s.

use ffmpeg::{Rational, Rescale};
use ffmpeg_next as ffmpeg;

use crate::arguments::Keyframes;

/// How far apart key frames are put by a rule, in nanoseconds: the two seconds every conversion of a stream agrees
/// on.
const GRID_NS: i64 = 2_000_000_000;
/// How far the first picture's own time may be from when a conversion was told it begins and still be on the same
/// clock, in nanoseconds: the first picture encoded has been seen to come as much as a second after the one the
/// input began with.
const NEAR_NS: i64 = 5_000_000_000;
/// A picture this close before one of the clock's two seconds is taken for the first of it: pictures are not
/// exactly on a clock.
const EARLY_NS: i64 = 5_000_000;
/// How far the input's clock may go back, or forward, between one frame and the next of the same track before it
/// is taken to have jumped, in seconds. Less than that back is frames out of order, and less forward frames lost.
const JUMP_BACK_SECONDS: i64 = 1;
pub(crate) const JUMP_AHEAD_SECONDS: i64 = 10;
/// How long after one track came to a jump another may still come to it, in seconds: a picture is sent ahead of the
/// sound that goes with it.
pub(crate) const APART_SECONDS: i64 = 5;

/// A clock counted in nanoseconds.
pub(crate) const NANOSECONDS: Rational = Rational(1, 1_000_000_000);

/// Whose clock what a split gives is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Clock {
    /// The input's times as they are, whatever they do.
    #[default]
    AsIs,
    /// The input's times, which go forward: one that goes back far ends the run.
    Kept,
    /// Counted from the first frame, at 0, going on across a jump of the input's clock as if there had been none.
    Counted,
    /// As `Counted`, the first picture shown (the first sound heard, with none) at this many milliseconds on the
    /// item's clock.
    Began(u64),
}

/// The input's clock went back far, and the clock is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WentBack;

/// What is done with a packet read once a kept clock has gone back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    /// Of before the jump: given.
    Before,
    /// Of after it: not given.
    Over,
    /// Nothing of before it is still to come: the input is read no further.
    Read,
}

/// A jump back of a kept clock that has been met: each track still gives what it has of before it, and no more.
#[derive(Debug)]
pub(crate) struct Jump {
    /// The first time over it, and the furthest any track had got before it, in ticks of the clock.
    over: i64,
    before: i64,
    /// Which tracks have come to it.
    came: Vec<bool>,
    /// [`APART_SECONDS`], how far a track that has come to it goes back at least, and how far one that never gave
    /// anything must be behind to be over it, in ticks.
    apart: i64,
    slack: i64,
    back: i64,
}

impl Jump {
    /// Met on `track` at `over`, where `gave` is what each track was last given at, in ticks of `base`.
    pub(crate) fn new(track: usize, over: i64, gave: &[Option<i64>], base: Rational) -> Jump {
        let ticks = |seconds: i64| seconds.rescale(Rational(1, 1), base);
        let mut came = alloc::vec![false; gave.len().max(track + 1)];
        came[track] = true;
        Jump {
            over,
            before: gave.iter().flatten().max().copied().unwrap_or(over),
            came,
            apart: ticks(APART_SECONDS),
            slack: ticks(1) / 10,
            back: ticks(JUMP_BACK_SECONDS),
        }
    }

    /// Whether every track has come to it.
    pub(crate) fn all_came(&self) -> bool {
        self.came.iter().all(|came| *came)
    }

    /// What is done with a packet of `track` at `at`, the track last given at `last`. A track's own times go forward,
    /// so one that goes back at all after another did has come to the jump too.
    pub(crate) fn side(&mut self, track: usize, at: Option<i64>, last: Option<i64>) -> Side {
        let came = self.came.get(track).copied().unwrap_or(true);
        let Some(at) = at else {
            return if came { Side::Over } else { Side::Before };
        };
        if came {
            return if at >= self.over.saturating_add(self.apart) {
                Side::Read
            } else {
                Side::Over
            };
        }
        let back = match last {
            Some(last) => at < last - self.slack,
            None => at < self.before - self.back,
        };
        if back {
            self.came[track] = true;
            if self.all_came() {
                Side::Read
            } else {
                Side::Over
            }
        } else if at > self.before.saturating_add(self.apart) {
            // It has run on past where the others jumped: it is not coming to it.
            Side::Read
        } else {
            Side::Before
        }
    }
}

/// Where the output's clock is against the input's, for every track of one conversion.
#[derive(Debug, Clone)]
pub(crate) struct Timeline {
    clock: Clock,
    /// The time base the difference is kept in.
    pub(crate) base: Rational,
    /// What is added to a time of the input, once there has been one.
    shift: Option<i64>,
    /// What was added on the other side of the last jump, and until when on the output's clock a track may be there.
    across: Option<(i64, i64)>,
    /// Where the first frame is put, in ticks of `base`.
    starts: i64,
    /// The last time each track was given, in ticks of `base`.
    pub(crate) last: alloc::vec::Vec<Option<i64>>,
}

impl Timeline {
    /// A timeline of `tracks` on `clock`, kept in ticks of `base`.
    pub(crate) fn new(clock: Clock, base: Rational, tracks: usize) -> Timeline {
        let starts = match clock {
            Clock::Began(began_ms) => i64::try_from(began_ms)
                .unwrap_or(i64::MAX)
                .rescale(Rational(1, 1000), base),
            _ => 0,
        };
        Timeline {
            clock,
            base,
            shift: None,
            across: None,
            starts,
            last: alloc::vec![None; tracks],
        }
    }

    /// Where the output's clock begins, when told: what is at `at` in ticks of `base` on the input's clock, but for
    /// the `primed` ticks of sound before what is heard and all before the input's zero, is put there. An input whose
    /// time is that already, within the millisecond it is told in, is not moved.
    pub(crate) fn begins(&mut self, at: i64, primed: i64, base: Rational) {
        if matches!(self.clock, Clock::Began(_)) && self.shift.is_none() {
            let at = (at + primed).max(0).rescale(base, self.base);
            let millisecond = 1i64.rescale(Rational(1, 1000), self.base).max(1) as u64;
            let same_ms = at.abs_diff(self.starts) < millisecond;
            self.shift = Some(if same_ms { 0 } else { self.starts - at });
        }
    }

    /// Whether the output's clock has begun, apart from the input's.
    pub(crate) fn begun(&self) -> bool {
        self.shift.is_some()
    }

    /// Where on the output's clock something of `track` is that is at `at` on the input's, both in ticks of
    /// `base`.
    ///
    /// # Errors
    ///
    /// The input's clock went back far, and the clock is kept.
    pub(crate) fn place(&mut self, track: usize, at: i64, base: Rational) -> Result<i64, WentBack> {
        if self.clock == Clock::AsIs {
            return Ok(at);
        }
        if track >= self.last.len() {
            self.last.resize(track + 1, None);
        }
        let ticks = |seconds: i64| seconds.rescale(Rational(1, 1), self.base);
        let given = at;
        let at = at.rescale(base, self.base);
        let last = self.last[track];
        // Ahead is measured from the furthest of all tracks: one that was away a while comes back where the others are.
        let furthest = self.last.iter().flatten().max().copied();
        let jumps = |shift: i64| {
            last.is_some_and(|last| {
                let from = at + shift;
                from < last - ticks(JUMP_BACK_SECONDS)
                    || from > furthest.unwrap_or(last) + ticks(JUMP_AHEAD_SECONDS)
            })
        };
        let mut jumped = jumps(self.shift.unwrap_or(0));
        if jumped
            && let Some((shift, until)) = self.across
            && at + shift <= until
            && !jumps(shift)
        {
            // Another track came to the jump first: until all have, each is on its own side of it.
            self.across = self.shift.replace(shift).map(|shift| (shift, until));
            jumped = false;
        }
        let placed = match (self.clock, jumped, last) {
            // A clock that is kept is the input's, and going forward is what a clock does.
            (Clock::Kept, true, Some(last)) if at < last => {
                return Err(WentBack);
            }
            (Clock::Kept, _, _) => at,
            (_, true, Some(last)) => {
                // It goes on a frame after where it was.
                let on = last + 1i64.rescale(Rational(1, 30), self.base).max(1);
                let until = on + ticks(APART_SECONDS);
                self.across = self.shift.replace(on - at).map(|shift| (shift, until));
                on
            }
            (_, _, _) => at + *self.shift.get_or_insert(self.starts - at),
        };
        self.last[track] = Some(match last {
            Some(last) if !jumped => last.max(placed),
            _ => placed,
        });
        // Moved in the track's own ticks, every time by as many: a coarser base would jolt it.
        Ok(given + self.shift.unwrap_or(0).rescale(self.base, base))
    }
}

/// Which pictures are marked as key frames by a rule.
#[derive(Debug, Clone)]
pub(crate) struct Marks {
    keyframes: Keyframes,
    /// The time of the first picture, once it has come.
    first: Option<i64>,
    /// How many were marked by counting, or the stretch of the clock the last picture was in.
    counted: i64,
    stretch: Option<i64>,
}

impl Marks {
    pub(crate) fn new(keyframes: Keyframes) -> Marks {
        Marks {
            keyframes,
            first: None,
            counted: 0,
            stretch: None,
        }
    }

    /// Whether the input's key frames are the output's, so one of a picture left out goes to the next.
    pub(crate) fn follows_the_source(&self) -> bool {
        matches!(self.keyframes, Keyframes::Source | Keyframes::Found { .. })
    }

    /// Takes a picture at `at_ns`, which the input has as a key frame or not. Answers whether it is to be one.
    pub(crate) fn marks(&mut self, at_ns: i64, of_the_source: bool) -> bool {
        let since = at_ns - *self.first.get_or_insert(at_ns);
        match self.keyframes {
            // One that was to be found out and was not is the input's.
            Keyframes::Source | Keyframes::Found { .. } => of_the_source,
            Keyframes::Counted => {
                let due = since >= self.counted * GRID_NS;
                if due {
                    // Two seconds without a picture want none after it.
                    self.counted = since / GRID_NS + 1;
                }
                due
            }
            Keyframes::Clock { began_ms } => {
                // The pictures' own times are the input's clock where the first of them is about when the
                // conversion was told it begins, and then each is where it says: the first to be encoded need not
                // be the one the input began with. Times that are some other clock's are counted on from the time
                // that was told.
                let began_ns = i64::try_from(began_ms)
                    .unwrap_or(i64::MAX / 1_000_000)
                    .saturating_mul(1_000_000);
                let first = at_ns - since;
                let on_the_clock = match (first - began_ns).abs() < NEAR_NS {
                    true => at_ns,
                    false => began_ns + since,
                };
                let stretch = (on_the_clock + EARLY_NS) / GRID_NS;
                let begins = self.stretch.is_some_and(|last| stretch > last);
                self.stretch = Some(stretch);
                begins
            }
        }
    }
}

/// How many of an input's first pictures say how often they come.
pub(crate) const TOLD_BY: usize = 3;

/// The rates pictures are broadcast and filmed at.
const USUAL: [Rational; 8] = [
    Rational(24_000, 1001),
    Rational(24, 1),
    Rational(25, 1),
    Rational(30_000, 1001),
    Rational(30, 1),
    Rational(50, 1),
    Rational(60_000, 1001),
    Rational(60, 1),
];

/// How many pictures a second an input has, by the times of its first ones in nanoseconds. What it states is kept
/// while they come about that often. An input read from its middle may state how many fields there are, or how
/// its clock ticks, and an encoder told that many pictures gives each the bits of a part of one. Then it is the
/// usual rate nearest how far apart they are, or just that.
pub(crate) fn rate_of(stated: Rational, times: &[i64]) -> Rational {
    let apart = times
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .filter(|apart| *apart > 0)
        .min();
    let Some(apart) = apart else {
        return stated;
    };
    let come = 1e9 / apart as f64;
    let said = f64::from(stated);
    if said > 0.0 && come / said < 1.5 && said / come < 1.5 {
        return stated;
    }
    let off = |usual: &Rational| (f64::from(*usual) / come - 1.0).abs();
    USUAL
        .iter()
        .min_by(|one, other| off(one).total_cmp(&off(other)))
        .filter(|usual| off(usual) < 0.02)
        .copied()
        .unwrap_or_else(|| {
            let microseconds = (apart / 1000).clamp(1, i64::from(i32::MAX)) as i32;
            Rational(1_000_000, microseconds).reduce()
        })
}

/// The rate MPEG-2 writes for pictures that come at `rate`. Its stream says one of [`USUAL`], times one to four over
/// one to thirty-two, and its encoder, which reads the rate from its time base, takes no other: `rate` where it is
/// one, else the next usual one.
pub(crate) fn mpeg_rate(rate: Rational) -> Rational {
    let (of, per) = (i64::from(rate.numerator()), i64::from(rate.denominator()));
    let said = USUAL.iter().any(|usual| {
        let (times_of, times_per) = (i64::from(usual.numerator()), i64::from(usual.denominator()));
        (1..=4).any(|up| (1..=32).any(|down| of * times_per * down == times_of * up * per))
    });
    if said {
        return rate;
    }
    // A rate written short, as 29.97 is for 30000/1001, is that one.
    let enough = |usual: &&Rational| f64::from(**usual) >= f64::from(rate) * 0.999;
    *USUAL.iter().find(enough).unwrap_or(&USUAL[USUAL.len() - 1])
}

/// The bit rate, in kbit/s, a picture of `width` by `height` at `rate` pictures a second is given when none is
/// asked for: three bits a second for each pixel of H.264 at thirty pictures a second (2.8 Mbit/s at 720p, 6.2 at
/// 1080p), more for more pictures by the root of how many more, and less for the codecs that need less.
pub(crate) fn bitrate_for(codec: &str, width: u32, height: u32, rate: f64) -> u32 {
    let pixels = f64::from(width) * f64::from(height);
    let faster = (rate / 30.0).max(0.25).sqrt();
    let needs = match codec {
        "hevc" => 0.6,
        "av1" => 0.5,
        _ => 1.0,
    };
    ((pixels * 3.0 * faster * needs / 1000.0).round() as u32).max(300)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The picture's and a sound's places among a conversion's tracks.
    const PICTURE: usize = 0;
    const SOUND: usize = 1;

    #[test]
    fn after_a_jump_each_track_gives_what_it_has_of_before_it() {
        let base = Rational(1, 1000);
        // The picture jumps back a minute from 100 s; the sound is 300 ms behind, and there is a third track.
        let gave = [Some(100_000), Some(99_700), None];
        let mut jump = Jump::new(PICTURE, 40_033, &gave, base);
        assert_eq!(jump.side(PICTURE, Some(40_066), gave[0]), Side::Over);
        assert_eq!(jump.side(SOUND, Some(99_732), gave[1]), Side::Before);
        assert_eq!(jump.side(SOUND, Some(99_764), Some(99_732)), Side::Before);
        // One that gave nothing before and is a jump behind is over it.
        assert_eq!(jump.side(2, Some(40_100), None), Side::Over);
        assert!(!jump.all_came());
        // The last to come to it: nothing more is to be read.
        assert_eq!(jump.side(SOUND, Some(39_800), Some(99_764)), Side::Read);

        // A track that never comes to it is followed only so far, and neither is the other side.
        let mut jump = Jump::new(PICTURE, 40_033, &gave[..2], base);
        assert_eq!(jump.side(SOUND, Some(104_000), gave[1]), Side::Before);
        assert_eq!(jump.side(SOUND, Some(105_100), gave[1]), Side::Read);
        assert_eq!(jump.side(PICTURE, Some(45_100), gave[0]), Side::Read);
    }

    #[test]
    fn mpeg2_is_given_a_rate_its_stream_can_say() {
        for (of, per) in [(30_000, 1001), (25, 1), (15, 1), (12, 1), (120, 1)] {
            assert_eq!(mpeg_rate(Rational(of, per)), Rational(of, per));
        }
        // One it cannot is the next usual one, and a rate written short is the one it is short for.
        assert_eq!(mpeg_rate(Rational(2997, 100)), Rational(30_000, 1001));
        assert_eq!(mpeg_rate(Rational(17, 1)), Rational(24_000, 1001));
        assert_eq!(mpeg_rate(Rational(90_000, 1)), USUAL[USUAL.len() - 1]);
    }

    #[test]
    fn a_picture_with_no_bitrate_asked_is_given_one_for_its_size() {
        let half_hd = bitrate_for("h264", 1280, 720, 30.0);
        let full_hd = bitrate_for("h264", 1920, 1080, 30.0);
        assert_eq!(half_hd, 2765);
        assert_eq!(full_hd, 6221);
        // Twice the pictures are not twice the bits.
        let fast = bitrate_for("h264", 1280, 720, 60.0);
        assert!(fast > half_hd && fast < half_hd * 2, "{fast}");
        assert!(bitrate_for("hevc", 1920, 1080, 30.0) < full_hd);
        // A picture however small has enough to be one.
        assert_eq!(bitrate_for("h264", 160, 90, 5.0), 300);
    }

    #[test]
    fn the_rate_an_input_states_is_kept_only_while_its_pictures_come_that_often() {
        // Times of pictures so many nanoseconds apart, from wherever.
        let every = |apart: i64| {
            [
                7_000_000_000,
                7_000_000_000 + apart,
                7_000_000_000 + 2 * apart,
            ]
        };
        let ntsc = Rational(30_000, 1001);
        // As stated: kept as it was said, whatever is nearest.
        assert_eq!(rate_of(ntsc, &every(33_366_667)), ntsc);
        assert_eq!(
            rate_of(Rational(30, 1), &every(33_366_667)),
            Rational(30, 1)
        );
        // A film in a broadcast, every other picture shown longer: no rate comes at one distance, and the one
        // stated is about it.
        let film = Rational(24_000, 1001);
        assert_eq!(rate_of(film, &[0, 33_366_667, 83_416_667]), film);
        // The fields of the pictures counted, or the ticks of the clock.
        assert_eq!(rate_of(Rational(60_000, 1001), &every(33_366_667)), ntsc);
        assert_eq!(rate_of(Rational(90_000, 1), &every(33_366_667)), ntsc);
        assert_eq!(
            rate_of(Rational(90_000, 1), &every(40_000_000)),
            Rational(25, 1)
        );
        // A picture lost between the first two: the nearer two say it.
        assert_eq!(
            rate_of(Rational(90_000, 1), &[0, 66_733_333, 100_100_000]),
            ntsc
        );
        // No rate that is usual: what the distance comes to.
        assert_eq!(
            rate_of(Rational(90_000, 1), &every(100_000_000)),
            Rational(10, 1)
        );
        // Nothing to tell by: as stated.
        assert_eq!(rate_of(ntsc, &[5]), ntsc);
        assert_eq!(rate_of(ntsc, &[5, 5, 5]), ntsc);
    }

    #[test]
    fn keyframes_are_marked_by_counting_by_the_clock_or_where_the_input_has_them() {
        // Thirty pictures a second, less a thousandth: six seconds of them.
        let pictures = || (0..180i64).map(|picture| picture * 33_366_667);
        let marked = |keyframes: Keyframes, began_ns: i64| {
            let mut marks = Marks::new(keyframes);
            pictures()
                .filter(|at| marks.marks(began_ns + at, at % 5 == 0))
                .map(|at| at / 33_366_667)
                .collect::<alloc::vec::Vec<_>>()
        };
        // Counted from the first picture, which is one, wherever on a clock that is.
        assert_eq!(marked(Keyframes::Counted, 0), [0, 60, 120]);
        assert_eq!(marked(Keyframes::Counted, 777_000_000), [0, 60, 120]);
        // By the clock, the first picture is at 9.3 seconds of it: the next two seconds begin 0.7, 2.7 and 4.7
        // seconds on, and the first picture is left to the encoder, which begins with one.
        let clock = Keyframes::Clock { began_ms: 9_300 };
        assert_eq!(marked(clock, 0), [21, 81, 141]);
        // Whatever time the pictures themselves have, the clock is the one the conversion was told.
        assert_eq!(marked(clock, 123_456_789_000), [21, 81, 141]);
        // Pictures on that clock whose first is not the one it was told of, but half a second on: each is where
        // its own time says, and the two seconds still begin where the clock's do.
        assert_eq!(marked(clock, 9_810_000_000), [6, 66, 126]);
        assert_eq!(marked(clock, 9_300_000_000), [21, 81, 141]);
        assert_eq!(marked(Keyframes::Source, 0).len(), 36);
    }

    #[test]
    fn one_key_frame_is_counted_after_a_time_without_pictures() {
        let mut marks = Marks::new(Keyframes::Counted);
        // A second of pictures, a minute of none, and four seconds.
        let pictures = (0..30i64).chain(1830..1950);
        let marked: alloc::vec::Vec<i64> = pictures
            .filter(|picture| marks.marks(picture * 33_333_334, false))
            .collect();
        assert_eq!(marked, [0, 1830, 1860, 1920]);
    }

    #[test]
    fn an_output_that_does_not_keep_the_clock_counts_from_its_first_frame_across_a_jump() {
        let base = Rational(1, 90_000);
        let mut timeline = Timeline::new(Clock::Counted, base, 2);
        let mut place = |track, at| timeline.place(track, at, base).expect("placed");
        assert_eq!(place(SOUND, 8_000_000), 0);
        assert_eq!(place(PICTURE, 8_090_000), 90_000);
        assert_eq!(place(PICTURE, 8_093_003), 93_003);
        // A little back is frames out of order, and stays so.
        assert_eq!(place(PICTURE, 8_090_000), 90_000);
        assert_eq!(place(PICTURE, 8_096_006), 96_006);
        // The input's clock begins again: the output goes on a frame after where it was, and the sound with it.
        assert_eq!(place(PICTURE, 3_000), 99_006);
        assert_eq!(place(PICTURE, 6_003), 102_009);
        assert_eq!(place(SOUND, 1_500), 97_506);
    }

    #[test]
    fn a_sound_that_comes_to_a_jump_after_the_picture_moves_neither() {
        let base = Rational(1, 90_000);
        for jump in [5_400_000, -5_400_000] {
            let mut timeline = Timeline::new(Clock::Counted, base, 2);
            // Two seconds of 25 pictures a second and of sound in frames of 32 ms: the picture jumps after half a
            // second, and the sound half a second later.
            let pictures = (0..50).map(|frame| (frame * 3_600, PICTURE, 45_000));
            let sounds = (0..62).map(|frame| (frame * 2_880, SOUND, 90_000));
            let mut sent: alloc::vec::Vec<(i64, usize, i64)> = pictures.chain(sounds).collect();
            sent.sort_unstable();
            for (at, track, jumps_at) in sent {
                let jumped = if at >= jumps_at { jump } else { 0 };
                let given = 8_000_000 + at + jumped;
                let placed = timeline.place(track, given, base).expect("placed");
                // The first picture over it is put a thirtieth of a second after the last, and all with it.
                assert!((placed - at).abs() <= 600, "{jump}: {at} at {placed}");
            }
        }
    }

    #[test]
    fn a_track_that_was_away_comes_back_where_the_others_are() {
        let base = Rational(1, 90_000);
        let mut timeline = Timeline::new(Clock::Counted, base, 2);
        let mut place = |track, at| timeline.place(track, at, base).expect("placed");
        assert_eq!((place(PICTURE, 0), place(SOUND, 0)), (0, 0));
        // The sound stops, and the picture goes on for a minute.
        for second in 1..=60 {
            assert_eq!(place(PICTURE, second * 90_000), second * 90_000);
        }
        assert_eq!(place(SOUND, 60 * 90_000), 60 * 90_000);
    }

    #[test]
    fn an_output_told_where_it_begins_puts_its_first_frame_there_whatever_the_inputs_times() {
        let base = Rational(1, 90_000);
        // A Matroska cut at ten minutes, its own times begun again at 0.
        let mut timeline = Timeline::new(Clock::Began(600_000), base, 2);
        assert_eq!(timeline.place(PICTURE, 0, base), Ok(54_000_000));
        assert_eq!(timeline.place(PICTURE, 3_003, base), Ok(54_003_003));
        let thousandths = Rational(1, 1000);
        assert_eq!(timeline.place(SOUND, 21, thousandths), Ok(600_021));
    }

    #[test]
    fn sound_that_primes_a_decoder_does_not_move_what_an_output_begins_with() {
        let base = Rational(1, 90_000);
        let thousandths = Rational(1, 1000);
        // From the start: the container counts the priming before zero, whether it says how much or not.
        for primed in [23, 0] {
            let mut timeline = Timeline::new(Clock::Began(0), base, 2);
            timeline.begins(-23, primed, thousandths);
            assert_eq!(timeline.place(SOUND, -23, thousandths), Ok(-23));
            timeline.begins(0, 0, base);
            assert_eq!(timeline.place(PICTURE, 0, base), Ok(0));
        }
        // From a minute in, where sound comes first, by its priming earlier than the container has it.
        let mut timeline = Timeline::new(Clock::Began(60_000), base, 2);
        timeline.begins(59_977, 23, thousandths);
        assert_eq!(timeline.place(SOUND, 59_977, thousandths), Ok(59_977));
        assert_eq!(timeline.place(PICTURE, 5_400_000, base), Ok(5_400_000));
    }

    #[test]
    fn an_output_that_keeps_the_clock_has_the_inputs_times_and_ends_when_it_goes_back() {
        let base = Rational(1, 90_000);
        let mut timeline = Timeline::new(Clock::Kept, base, 2);
        assert_eq!(timeline.place(PICTURE, 8_090_000, base), Ok(8_090_000));
        // Forward is what a clock does, however far.
        assert_eq!(timeline.place(PICTURE, 98_090_000, base), Ok(98_090_000));
        // In another track's time base, it is still its own time.
        let samples = Rational(1, 48_000);
        assert_eq!(timeline.place(SOUND, 52_314_667, samples), Ok(52_314_667));
        assert_eq!(timeline.place(PICTURE, 3_000, base), Err(WentBack));
        // As it is, nothing is placed.
        let mut as_is = Timeline::new(Clock::AsIs, base, 2);
        assert_eq!(as_is.place(PICTURE, 3_000, base), Ok(3_000));
    }
}
