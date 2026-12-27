//! A part on a thread of its own gives what it gives without one, and what comes after it does not wait for it.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::time::Duration;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use cibucan::guatiao::Map;
use cibucan::guatiao::library::ProviderError;
use cibucan::unit::{Unit, unit_of_vec};

use super::super::apart::Apart;
use super::super::parts::Part;

/// What a [`Doubles`] does at the unit whose byte is 9.
#[derive(Clone, Copy, PartialEq)]
enum At9 {
    Goes,
    Fails,
    Panics,
}

/// Gives each unit twice, its description changed at each byte divisible by four; waits for `go` before each it takes.
struct Doubles {
    go: Option<Receiver<()>>,
    at_9: At9,
    out: Vec<Unit>,
    telling: super::super::parts::Telling,
    ended: bool,
}

impl Doubles {
    fn new(at_9: At9) -> Doubles {
        Doubles {
            go: None,
            at_9,
            out: Vec::new(),
            telling: Default::default(),
            ended: false,
        }
    }
}

fn numbered(number: u64) -> Map {
    let mut map = Map::new();
    map.set("number", number);
    map
}

impl Part for Doubles {
    fn described(&mut self, _input: u32, _description: &Map) -> Result<(), ProviderError> {
        Ok(())
    }
    fn put(&mut self, _input: u32, unit: Unit) -> Result<Option<Unit>, ProviderError> {
        if !self.out.is_empty() {
            return Ok(Some(unit));
        }
        if let Some(go) = &self.go {
            let _ = go.recv();
        }
        let byte = unit.bytes(0).expect("a byte")[0];
        match self.at_9 {
            At9::Fails if byte == 9 => return Err(cibucan::error::bad_value("no nine")),
            At9::Panics if byte == 9 => panic!("no nine, on purpose"),
            _ => {}
        }
        self.telling.say(numbered(u64::from(byte / 4)), false);
        for _ in 0..2 {
            self.out.push(unit_of_vec(alloc::vec![byte]));
            self.telling.made();
        }
        Ok(None)
    }
    fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
        self.ended = true;
        Ok(())
    }
    fn take(&mut self, _output: u32) -> Result<Option<Unit>, ProviderError> {
        if self.out.is_empty() {
            return Ok(None);
        }
        self.telling.taken();
        Ok(Some(self.out.remove(0)))
    }
    fn ended(&self, _output: u32) -> bool {
        self.ended && self.out.is_empty()
    }
    fn describe(&self, _output: u32) -> Option<Map> {
        self.telling.describe()
    }
    fn changes(&self, _output: u32) -> u64 {
        self.telling.changes()
    }
}

/// Each unit `part` gives of twenty, with its description's number, and why it failed, if it did.
fn all_of(part: &mut dyn Part) -> (Vec<(u8, u64)>, Option<ProviderError>) {
    let mut given = Vec::new();
    let mut next = 0u8;
    let mut held = None;
    let mut told_end = false;
    let mut seen = 0;
    part.described(0, &Map::new()).expect("described");
    let since = Instant::now();
    loop {
        assert!(since.elapsed() < Duration::from_secs(30), "it never ended");
        if let Err(why) = part.check() {
            return (given, Some(why));
        }
        while held.is_some() || next < 20 {
            let unit = held.take().unwrap_or_else(|| {
                next += 1;
                unit_of_vec(alloc::vec![next - 1])
            });
            held = part.put(0, unit).expect("put");
            if held.is_some() {
                break;
            }
        }
        if held.is_none() && next == 20 && !told_end {
            told_end = true;
            part.end(0).expect("end");
        }
        loop {
            let changes = part.changes(0);
            match part.take(0) {
                Ok(Some(unit)) => {
                    let described = part.describe(0).expect("described");
                    let number: u64 = described
                        .get("number")
                        .and_then(|value| cibucan::guatiao::FromValue::from_value(value).ok())
                        .expect("a number");
                    // A change is counted from the first unit of it, no sooner and no later.
                    assert_eq!(changes, number, "at {given:?}");
                    assert!(changes >= seen);
                    seen = changes;
                    given.push((unit.bytes(0).expect("a byte")[0], number));
                }
                Ok(None) => break,
                Err(why) => return (given, Some(why)),
            }
        }
        if part.ended(0) {
            return (given, None);
        }
        std::thread::yield_now();
    }
}

fn apart(part: Doubles) -> Apart {
    Apart::new(part, Arc::new(|| {})).expect("a thread")
}

#[test]
fn a_part_on_its_own_thread_gives_the_same_in_the_same_order() {
    let (alone, failed) = all_of(&mut Doubles::new(At9::Goes));
    assert!(failed.is_none() && alone.len() == 40, "{alone:?}");
    for _ in 0..50 {
        let (given, failed) = all_of(&mut apart(Doubles::new(At9::Goes)));
        assert!(failed.is_none(), "{failed:?}");
        assert_eq!(given, alone);
    }
}

#[test]
fn a_part_that_fails_on_its_own_thread_says_why_after_what_it_made() {
    let (alone, _) = all_of(&mut Doubles::new(At9::Goes));
    let (given, failed) = all_of(&mut apart(Doubles::new(At9::Fails)));
    assert_eq!(given, alone[..18]);
    assert!(failed.is_some_and(|why| why.message().contains("no nine")));
    let (given, failed) = all_of(&mut apart(Doubles::new(At9::Panics)));
    assert_eq!(given, alone[..18]);
    assert!(failed.is_some_and(|why| why.message().contains("stopped")));
}

#[test]
fn who_feeds_a_part_on_its_own_thread_never_waits_for_it() {
    let (go, waits): (Sender<()>, _) = channel();
    let mut part = apart(Doubles {
        go: Some(waits),
        ..Doubles::new(At9::Goes)
    });
    // It holds the first unit for as long as nobody lets it go: the others wait in line, until the line is full.
    let mut taken = 0;
    while part
        .put(0, unit_of_vec(alloc::vec![0]))
        .expect("put")
        .is_none()
    {
        taken += 1;
        assert!(taken < 100, "it takes without end");
    }
    assert!(taken >= 8, "{taken}");
    assert!(part.take(0).expect("nothing yet").is_none());
    // Dropped as it stands, it ends once what it does lets it: nothing it still had is done.
    drop(go);
    drop(part);
}

#[test]
fn a_unit_made_after_its_changes_were_asked_waits_for_the_next_asking() {
    let (go, waits): (Sender<()>, _) = channel();
    let (woken, wakes) = channel();
    let wake = Arc::new(move || {
        let _ = woken.send(());
    });
    let doubles = Doubles {
        go: Some(waits),
        ..Doubles::new(At9::Goes)
    };
    let mut part = Apart::new(doubles, wake).expect("a thread");
    let out = |part: &Apart, count: usize| {
        while !part.state().contains(&format!("out {count} ")) {
            wakes
                .recv_timeout(Duration::from_secs(30))
                .expect("it works on");
        }
    };
    for byte in [0, 4] {
        let unit = unit_of_vec(alloc::vec![byte]);
        assert!(part.put(0, unit).expect("put").is_none());
    }
    go.send(()).expect("it waits");
    out(&part, 2);
    for _ in 0..2 {
        assert_eq!(part.changes(0), 0);
        assert!(part.take(0).expect("taken").is_some());
    }
    // Asked while there is none, and answered: the unit that comes now is the first of another description.
    assert_eq!(part.changes(0), 0);
    go.send(()).expect("it waits");
    out(&part, 2);
    assert!(part.take(0).expect("not yet").is_none());
    assert_eq!(part.changes(0), 1);
    assert!(part.take(0).expect("taken").is_some());
}
