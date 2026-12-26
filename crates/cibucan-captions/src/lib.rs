//! The captions a broadcast carries inside its picture, as words.
//!
//! North American television sends its captions as pairs of bytes beside
//! each picture: CEA-608, carried as ATSC A/53 describes, in the user
//! data of an MPEG-2 picture or a message of an H.264 one. A player that
//! decodes the picture may or may not do anything with them. This reads
//! them out of a transport stream without decoding any picture.
//!
//! | module | is |
//! | --- | --- |
//! | [`ts`] | the pictures of a transport stream's first program, each with the time it is shown at |
//! | [`picture`] | the caption pairs beside one picture, MPEG-2 or H.264 |
//! | [`cea608`] | what a run of pairs puts on a screen of fifteen rows |
//! | [`cea708`] | the newer captions: packets, services, windows |
//!
//! [`Captions`] is all of them together: transport stream in, or the
//! pictures of whoever has them already, and what is on each service's
//! screen out, each time it changes.
//!
//! A broadcast has several services at once. The older captions have
//! four, two to a field (`cc1` to `cc4`): the programme's own language
//! is the first, and a second language is by custom the third. The
//! newer ones have up to sixty-three (`dtv1` on), the first two by
//! custom the same two languages again.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

pub mod cea608;
pub mod cea708;
pub mod picture;
pub mod ts;

use alloc::collections::BinaryHeap;
use core::fmt;
use core::str::FromStr;
use std::collections::HashMap;

use picture::Kind;

/// One of a broadcast's caption services.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Service {
    /// One of the four of the older captions, CEA-608, from 1.
    Cc(u8),
    /// One of the newer captions, CEA-708, from 1.
    Dtv(u8),
}

impl Default for Service {
    /// The programme's own language, as every broadcast with captions
    /// at all sends it.
    fn default() -> Service {
        Service::Cc(1)
    }
}

impl fmt::Display for Service {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Service::Cc(number) => write!(f, "cc{number}"),
            Service::Dtv(number) => write!(f, "dtv{number}"),
        }
    }
}

impl FromStr for Service {
    type Err = ();

    /// A service by the name it is written with: `cc3`, `dtv2`.
    fn from_str(name: &str) -> Result<Service, ()> {
        let numbered = |digits: &str, most: u8| match digits.parse::<u8>() {
            Ok(number) if (1..=most).contains(&number) => Ok(number),
            _ => Err(()),
        };
        match (name.strip_prefix("cc"), name.strip_prefix("dtv")) {
            (Some(digits), _) => numbered(digits, 4).map(Service::Cc),
            (_, Some(digits)) => numbered(digits, 63).map(Service::Dtv),
            _ => Err(()),
        }
    }
}

/// What is on one service's screen from some moment on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Caption {
    /// When, on the stream's own clock, in milliseconds.
    pub time_ms: u64,
    /// Whose screen.
    pub service: Service,
    /// The rows that have anything, top to bottom. Empty when the screen
    /// was cleared.
    pub lines: Vec<String>,
}

/// How many pictures are held to be put in the order they are shown in:
/// a picture that is shown between two others is sent after both.
const REORDERED: usize = 6;

/// How far back a picture may be from the latest before it to be out of
/// order, in the 90 kHz clock: two seconds. Further, the stream's clock
/// began again.
const STEP_90K: u64 = 180_000;

/// One picture's pairs, ordered by when it is shown and, among pictures
/// of one time, by arrival.
#[derive(Debug, PartialEq, Eq)]
struct Held {
    /// Which run of the clock its time is of.
    run: u64,
    time: u64,
    arrived: u64,
    pairs: Vec<picture::Pair>,
}

impl Ord for Held {
    fn cmp(&self, other: &Held) -> core::cmp::Ordering {
        // The heap gives its greatest first: the earliest is that.
        (other.run, other.time, other.arrived).cmp(&(self.run, self.time, self.arrived))
    }
}

impl PartialOrd for Held {
    fn partial_cmp(&self, other: &Held) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Reads a transport stream's captions as it arrives.
#[derive(Debug)]
pub struct Captions {
    pictures: ts::Pictures,
    held: BinaryHeap<Held>,
    arrived: u64,
    /// The run of the clock being read, and the latest time in it.
    run: (u64, u64),
    /// The four screens of the older captions: the two channels of the
    /// first field, then the two of the second.
    screens: [cea608::Screen; 4],
    packets: cea708::Packets,
    /// What each service last had on its screen.
    shown: HashMap<Service, Vec<String>>,
}

impl Default for Captions {
    fn default() -> Captions {
        Captions {
            pictures: ts::Pictures::default(),
            held: BinaryHeap::new(),
            arrived: 0,
            run: (0, 0),
            screens: [false, true, false, true].map(cea608::Screen::of),
            packets: cea708::Packets::default(),
            shown: HashMap::new(),
        }
    }
}

impl Captions {
    /// A reader that has seen nothing.
    pub fn new() -> Captions {
        Captions::default()
    }

    /// Takes the next bytes of the stream, cut anywhere, and answers
    /// every change of what is on a service's screen that they
    /// complete, in the order they happen.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Caption> {
        let pictures = self.pictures.push(bytes);
        let mut changes = Vec::new();
        for picture in pictures {
            changes.extend(self.picture(picture.codec, picture.time_90k, &picture.data));
        }
        changes
    }

    /// Takes one picture from whoever has the stream apart already, and
    /// answers as [`push`](Captions::push) does. Pictures come in the
    /// order they are sent in; `time_90k` is when this one is shown, and
    /// `data` its bytes as the stream has them, of which only what comes
    /// before its slices is looked at. H.264 is a stream of NAL units
    /// after start codes, not units after their lengths, as MP4 has it.
    ///
    /// A reader is given a transport stream or pictures, not both.
    pub fn picture(&mut self, codec: ts::Codec, time_90k: u64, data: &[u8]) -> Vec<Caption> {
        let pairs = picture::all(codec, data);
        self.arrived += 1;
        let (run, latest) = self.run;
        self.run = match time_90k.saturating_add(STEP_90K) < latest {
            true => (run + 1, time_90k),
            false => (run, latest.max(time_90k)),
        };
        self.held.push(Held {
            run: self.run.0,
            time: time_90k,
            arrived: self.arrived,
            pairs,
        });
        let mut changes = Vec::new();
        while self.held.len() > REORDERED {
            self.next(&mut changes);
        }
        changes
    }

    /// Answers what the last pictures change, which are held until it is
    /// known that none is shown before them. For a stream that has
    /// ended; what is pushed after is of another.
    pub fn finish(&mut self) -> Vec<Caption> {
        let mut changes = Vec::new();
        if let Some(last) = self.pictures.finish() {
            changes.extend(self.picture(last.codec, last.time_90k, &last.data));
        }
        while !self.held.is_empty() {
            self.next(&mut changes);
        }
        *self = Captions::new();
        changes
    }

    /// Reads the pairs of the held picture that is shown first.
    fn next(&mut self, changes: &mut Vec<Caption>) {
        let Some(next) = self.held.pop() else { return };
        for pair in next.pairs {
            for (service, lines) in self.take(pair) {
                if self.shown.get(&service) == Some(&lines) {
                    continue;
                }
                // A screen never written on has not changed by being
                // empty.
                if lines.is_empty() && !self.shown.contains_key(&service) {
                    continue;
                }
                self.shown.insert(service, lines.clone());
                changes.push(Caption {
                    time_ms: next.time / 90,
                    service,
                    lines,
                });
            }
        }
    }

    /// Takes one pair. Answers the screens it may have changed.
    fn take(&mut self, pair: picture::Pair) -> Vec<(Service, Vec<String>)> {
        let (first, second) = (pair.first, pair.second);
        let field = match pair.kind {
            Kind::FieldOne => 0,
            Kind::FieldTwo => 2,
            Kind::PacketStart | Kind::PacketData => {
                let changed = match pair.kind {
                    Kind::PacketStart => self.packets.start(first, second),
                    _ => self.packets.more(first, second),
                };
                let lines = |service: u8| (Service::Dtv(service), self.packets.lines(service));
                return changed.into_iter().map(lines).collect();
            }
        };
        let mut changed = Vec::new();
        for channel in 0..2 {
            let screen = &mut self.screens[field + channel];
            if screen.take(first, second) {
                let service = Service::Cc((field + channel + 1) as u8);
                changed.push((service, screen.lines()));
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cea608::tests::{spelled, twice};
    use crate::cea708::tests::{packet, window};
    use crate::picture::tests::{mpeg2, mpeg2_of};
    use crate::ts::tests::{pictured, tables};

    #[test]
    fn a_streams_captions_come_out_as_what_is_on_the_screen_and_when() {
        // Rolling up on two rows, a pair to a picture, a picture every
        // 3003 ticks; then pictures with nothing, which push the last
        // ones through.
        let mut pairs = twice(0x14, 0x25);
        pairs.extend(twice(0x14, 0x70));
        pairs.extend(spelled("HI YOU"));
        pairs.extend(twice(0x14, 0x2d));
        pairs.extend(spelled("OK"));
        let mut stream = tables(0x31, 0x02);
        let times = (0..).map(|n| 900_000 + n * 3003);
        for (pair, time) in pairs.iter().zip(times.clone()) {
            stream.extend(pictured(0x31, time, &mpeg2(&[*pair])));
        }
        for time in times.skip(pairs.len()).take(REORDERED + 2) {
            stream.extend(pictured(0x31, time, &mpeg2(&[])));
        }
        let mut captions = Captions::new();
        let said: Vec<Caption> = stream
            .chunks(700)
            .flat_map(|piece| captions.push(piece))
            .collect();
        // The same pictures given one by one say the same.
        let mut apart = Captions::new();
        let of_pictures: Vec<Caption> = ts::Pictures::default()
            .push(&stream)
            .iter()
            .flat_map(|one| apart.picture(one.codec, one.time_90k, &one.data))
            .collect();
        assert_eq!(of_pictures, said);
        let lines: Vec<Vec<&str>> = said
            .iter()
            .map(|caption| caption.lines.iter().map(String::as_str).collect())
            .collect();
        assert_eq!(
            lines,
            [
                vec!["HI"],
                vec!["HI Y"],
                vec!["HI YOU"],
                vec!["HI YOU", "OK"],
            ]
        );
        // The first words appeared with the fifth picture: two commands,
        // each twice, came before it.
        assert_eq!(said[0].time_ms, (900_000 + 4 * 3003) / 90);
    }

    #[test]
    fn words_stay_in_order_when_the_streams_clock_goes_back() {
        let mut pairs = twice(0x14, 0x25);
        pairs.extend(twice(0x14, 0x70));
        pairs.extend(spelled("ONE TWO THREE FOUR"));
        // Three pictures shown one after another are sent last first.
        let half = pairs.len() / 2 / 3 * 3;
        let blank = vec![None; REORDERED + 3];
        let mut stream = tables(0x31, 0x02);
        let mut shown: Vec<Option<(u8, u8)>> = pairs.into_iter().map(Some).collect();
        let after = shown.split_off(half);
        for (begins, part) in [(90_000_000, shown), (900_000, [after, blank].concat())] {
            let timed: Vec<_> = (0..).map(|n| begins + n * 3003).zip(part).collect();
            for three in timed.chunks(3) {
                for (time, pair) in three.iter().skip(2).chain(three.iter().take(2)) {
                    let pairs: Vec<_> = pair.iter().copied().collect();
                    stream.extend(pictured(0x31, *time, &mpeg2(&pairs)));
                }
            }
        }
        let said = Captions::new().push(&stream);
        let last = said.last().expect("something is said");
        assert_eq!(last.lines, ["ONE TWO THREE FOUR"]);
    }

    #[test]
    fn every_service_of_a_stream_is_read_and_said_by_name() {
        // To a picture: a pair of the first field for its first
        // service, one of the second field for the third service, and a
        // pair of a packet of the newer captions' second service.
        let mut first = twice(0x14, 0x25);
        first.extend(spelled("GOOD EVENING"));
        let mut third = twice(0x14, 0x25);
        third.extend(spelled("BUENAS NOCHES"));
        let mut newer = window(0, true, 60, 1);
        newer.extend(b"BONSOIR");
        let newer = packet(2, &newer);
        let most = first.len().max(third.len()).max(newer.len());
        let mut stream = tables(0x31, 0x02);
        for n in 0..most + REORDERED + 2 {
            let mut pairs = Vec::new();
            if let Some((a, b)) = first.get(n) {
                pairs.push((0xfc, *a, *b));
            }
            if let Some((a, b)) = third.get(n) {
                pairs.push((0xfd, *a, *b));
            }
            if let Some((begins, a, b)) = newer.get(n) {
                pairs.push((if *begins { 0xff } else { 0xfe }, *a, *b));
            }
            let time = 900_000 + n as u64 * 3003;
            stream.extend(pictured(0x31, time, &mpeg2_of(&pairs)));
        }
        let mut captions = Captions::new();
        let said = captions.push(&stream);
        let last = |service: Service| {
            let of = said.iter().rev().find(|caption| caption.service == service);
            of.map(|caption| caption.lines.join("|"))
        };
        assert_eq!(last(Service::Cc(1)).as_deref(), Some("GOOD EVENING"));
        assert_eq!(last(Service::Cc(3)).as_deref(), Some("BUENAS NOCHES"));
        assert_eq!(last(Service::Dtv(2)).as_deref(), Some("BONSOIR"));
        // The services nothing was sent for said nothing.
        assert_eq!(last(Service::Cc(2)), None);
        assert_eq!(last(Service::Cc(4)), None);
        assert_eq!(last(Service::Dtv(1)), None);
        // And each is known by the name it is written with.
        for (name, service) in [("cc1", Service::Cc(1)), ("dtv2", Service::Dtv(2))] {
            assert_eq!(name.parse(), Ok(service));
            assert_eq!(service.to_string(), name);
        }
        for not in ["cc0", "cc5", "dtv0", "dtv64", "3", "cc"] {
            assert_eq!(not.parse::<Service>(), Err(()), "{not}");
        }
    }

    #[test]
    fn pictures_sent_out_of_the_order_they_are_shown_in_are_read_in_it() {
        // As a broadcast sends them: a picture shown later before the
        // two shown between it and the one before.
        let mut pairs = twice(0x14, 0x29);
        pairs.extend(twice(0x14, 0x70));
        pairs.extend(spelled("ABCDEFGHIJKL"));
        let shown: Vec<u64> = (0..pairs.len() as u64)
            .map(|n| 900_000 + n * 3003)
            .collect();
        let mut sent: Vec<usize> = (0..pairs.len()).collect();
        for group in sent[1..].chunks_mut(3) {
            group.rotate_right(1);
        }
        let mut stream = tables(0x31, 0x02);
        for index in sent {
            stream.extend(pictured(0x31, shown[index], &mpeg2(&[pairs[index]])));
        }
        for extra in 0..(REORDERED as u64 + 2) {
            let time = shown[shown.len() - 1] + (extra + 1) * 3003;
            stream.extend(pictured(0x31, time, &mpeg2(&[])));
        }
        let mut captions = Captions::new();
        let said = captions.push(&stream);
        assert_eq!(
            said.last().map(|c| c.lines.clone()),
            Some(vec!["ABCDEFGHIJKL".to_string()])
        );
        // Each change is later than the one before.
        assert!(
            said.windows(2)
                .all(|pair| pair[0].time_ms < pair[1].time_ms)
        );
    }
}
