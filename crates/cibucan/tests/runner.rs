//! The runner: a description in its place between units, a stage that cannot take one, what live may drop, requests
//! to a running stage and from one, and a step that holds its units until its input ends.

extern crate alloc;

use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

use cibucan::guatiao::library::ProviderError;
use cibucan::guatiao::{Map, Value};
use cibucan::model::{Limit, property};
use cibucan::run::{Chain, Drain, Ended, Feed, Gone, Options, Waker};
use cibucan::testing::{HoldStep, MARK, PassStep, PoolFeed, TURN, within};
use cibucan::unit::{Pool, Slots, Unit, flags};
use cibucan::{Described, Open, RunHandle, Source, Step};

/// What a drain saw, in order.
#[derive(Debug, Clone, PartialEq)]
enum Seen {
    Described(Option<u64>),
    Unit(i64, u32),
}

fn turn(description: &Map) -> Option<u64> {
    description
        .get(TURN)
        .and_then(|value| u64::try_from(value).ok())
}

/// Records what it is given; keeps the units when `keep` is set, else gives them back at once.
#[derive(Clone, Default)]
struct Record {
    seen: Arc<Mutex<Vec<Seen>>>,
    kept: Arc<Mutex<Vec<Unit>>>,
    keep: bool,
    gate: Option<Arc<AtomicBool>>,
}

impl Drain for Record {
    fn take(&mut self, _output: u32, unit: Unit) -> Result<(), Gone> {
        if let Some(gate) = &self.gate {
            spin(|| gate.load(Ordering::Acquire));
        }
        self.seen
            .lock()
            .unwrap()
            .push(Seen::Unit(unit.start(), unit.flags()));
        if self.keep {
            self.kept.lock().unwrap().push(unit);
        }
        Ok(())
    }

    fn described(&mut self, _output: u32, description: &Map) {
        self.seen
            .lock()
            .unwrap()
            .push(Seen::Described(turn(description)));
    }
}

fn from_feed(at: u32) -> Source {
    Source { stage: None, at }
}

fn from_stage(stage: u32) -> Source {
    Source {
        stage: Some(stage),
        at: 0,
    }
}

fn open(
    step: &dyn Step,
    waker: &Waker,
    description: Map,
) -> cibucan::guatiao::library::Object<dyn cibucan::Run> {
    step.open(
        Open {
            edges: vec!["pass".to_string()],
            inputs: vec![Described {
                form: "acme.thing".to_string(),
                description,
            }],
            ..Open::default()
        },
        waker.signal(),
    )
    .expect("opens")
}

fn changing(after: u64) -> PassStep {
    let mut step = PassStep::new("acme.thing");
    step.change = Some((after, map_with(TURN, 1u64)));
    step
}

/// Checks what a drain saw: the first description, units 0 to `after`, the change, then the rest, the first of
/// which alone is marked.
fn check_order(seen: &[Seen], after: i64, count: i64) {
    assert_eq!(seen[0], Seen::Described(None), "{seen:?}");
    let mut at = 1;
    for start in 0..count {
        if start == after {
            assert_eq!(seen[at], Seen::Described(Some(1)), "at {start}: {seen:?}");
            at += 1;
        }
        match &seen[at] {
            Seen::Unit(place, set) => {
                assert_eq!(*place, start, "{seen:?}");
                assert_eq!(
                    set & flags::CHANGED != 0,
                    start == after,
                    "the first unit after the change alone is marked, at {start}"
                );
            }
            other => panic!("a unit at {start}, found {other:?}"),
        }
        at += 1;
    }
    assert_eq!(at, seen.len(), "nothing more: {seen:?}");
}

#[test]
fn a_change_of_description_passes_through_the_chain_in_its_place() {
    within(60, || {
        for (depth, batch) in [(1, 1), (8, 8), (3, 2)] {
            let mut chain = Chain::new(Options {
                depth,
                batch,
                live: false,
            });
            let feed = PoolFeed::new(8, 4, 100);
            let out = feed.out();
            let fed = chain.feed(Box::new(feed));
            let (a, b) = (Waker::new(), Waker::new());
            let first = chain.stage(open(&changing(40), &a, Map::new()), vec![from_feed(fed)], a);
            let second = chain.stage(
                open(&PassStep::new("acme.thing"), &b, Map::new()),
                vec![from_stage(first)],
                b,
            );
            // A tee: the changing stage's output goes to the second stage and to a drain of its own.
            let after = Record::default();
            let direct = Record::default();
            chain.drain(from_stage(second), Box::new(after.clone()), 0);
            chain.drain(from_stage(first), Box::new(direct.clone()), 0);
            let ended = chain.start().expect("starts").wait();
            assert!(matches!(ended, Ended::Finished), "{ended:?}");
            check_order(&after.seen.lock().unwrap(), 40, 100);
            check_order(&direct.seen.lock().unwrap(), 40, 100);
            assert_eq!(out(), 0);
        }
    });
}

#[test]
fn units_made_before_a_change_stay_readable_until_given_back_after_the_run_ended() {
    within(60, || {
        let mut chain = Chain::new(Options::default());
        let feed = PoolFeed::new(64, 4, 50);
        let out = feed.out();
        let fed = chain.feed(Box::new(feed));
        let a = Waker::new();
        let first = chain.stage(open(&changing(20), &a, Map::new()), vec![from_feed(fed)], a);
        let record = Record {
            keep: true,
            ..Record::default()
        };
        chain.drain(from_stage(first), Box::new(record.clone()), 0);
        let ended = chain.start().expect("starts").wait();
        assert!(matches!(ended, Ended::Finished), "{ended:?}");
        let kept = core::mem::take(&mut *record.kept.lock().unwrap());
        assert_eq!(kept.len(), 50);
        assert_eq!(out(), 50, "every unit is still held by the drain");
        for unit in &kept {
            assert_eq!(unit.bytes(0), Some(&[unit.start() as u8; 4][..]));
        }
        // Given back from another thread, the chain long gone.
        std::thread::spawn(move || drop(kept)).join().unwrap();
        assert_eq!(out(), 0);
    });
}

#[test]
fn a_stage_that_cannot_take_a_change_ends_the_chain_naming_itself() {
    within(60, || {
        let mut chain = Chain::new(Options::default());
        let feed = PoolFeed::new(32, 4, 20);
        let out = feed.out();
        let fed = chain.feed(Box::new(feed));
        let (a, b) = (Waker::new(), Waker::new());
        let first = chain.stage(open(&changing(5), &a, Map::new()), vec![from_feed(fed)], a);
        let hold = HoldStep {
            form: "acme.thing".to_string(),
            room: 64,
        };
        let held = hold
            .open(
                Open {
                    edges: vec!["hold".to_string()],
                    inputs: vec![Described::new("acme.thing")],
                    ..Open::default()
                },
                b.signal(),
            )
            .expect("opens");
        let second = chain.stage(held, vec![from_stage(first)], b);
        chain.drain(from_stage(second), Box::new(Record::default()), 0);
        match chain.start().expect("starts").wait() {
            Ended::Changed {
                stage,
                input,
                description,
            } => {
                assert_eq!((stage, input), (1, 0));
                assert_eq!(turn(&description), Some(1));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(out(), 0, "every unit is given back");
    });
}

/// Feeds `count` units through a pass-through to a drain that waits at its first unit until let go: answers how
/// many the drain took, how many were dropped, and whether a unit came marked as after a gap.
fn live(alone: bool, count: u64) -> (u64, u64, bool) {
    let mut chain = Chain::new(Options {
        depth: 2,
        batch: 1,
        live: true,
    });
    let feed = PoolFeed::new(64, 4, count);
    let out = feed.out();
    let description = if alone {
        map_with(property::ALONE, true)
    } else {
        Map::new()
    };
    let fed = chain.described_feed(Box::new(feed), description.clone());
    let a = Waker::new();
    let mut step = PassStep::new("acme.thing");
    step.alone = alone;
    let first = chain.stage(open(&step, &a, description), vec![from_feed(fed)], a);
    let gate = Arc::new(AtomicBool::new(false));
    let record = Record {
        gate: Some(Arc::clone(&gate)),
        ..Record::default()
    };
    chain.drain(from_stage(first), Box::new(record.clone()), 0);
    let running = chain.start().expect("starts");
    let drops = running.drops();
    if alone {
        // The feed never waits: it runs to its end while the drain is held, dropping on the way.
        spin(|| !(drops.total() == 0 || out() > 30));
    } else {
        // The feed waits: the pool's buffers run out behind the held drain, and nothing is dropped.
        spin(|| !(out() < 20));
        assert_eq!(drops.total(), 0);
    }
    gate.store(true, Ordering::Release);
    let ended = running.wait();
    assert!(matches!(ended, Ended::Finished), "{ended:?}");
    assert_eq!(out(), 0);
    let seen = record.seen.lock().unwrap();
    let taken = seen
        .iter()
        .filter(|seen| matches!(seen, Seen::Unit(..)))
        .count() as u64;
    let gap = seen
        .iter()
        .any(|seen| matches!(seen, Seen::Unit(_, set) if set & flags::GAP != 0));
    let per_link: u64 = drops.links().iter().map(|link| link.count).sum();
    assert_eq!(per_link, drops.total());
    (taken, drops.total(), gap)
}

#[test]
fn live_drops_only_units_that_stand_alone_and_counts_them_per_link() {
    within(60, || {
        let (taken, dropped, gap) = live(true, 2_000);
        assert!(dropped > 0);
        assert_eq!(taken + dropped, 2_000, "each unit is taken or dropped once");
        assert!(gap, "a unit after a dropped one says so");
        let (taken, dropped, gap) = live(false, 200);
        assert_eq!(
            (taken, dropped, gap),
            (200, 0, false),
            "the producer waited"
        );
    });
}

/// A feed of `first` units, then the rest once it was asked [`MARK`] (or let go by a test): it never waits on a
/// timer.
struct GateFeed {
    pool: Pool,
    sent: u64,
    first: u64,
    count: u64,
    open: Arc<AtomicBool>,
    asked: Arc<AtomicU64>,
    waker: Arc<Mutex<Option<Waker>>>,
}

impl GateFeed {
    fn new(first: u64, count: u64) -> GateFeed {
        let waker: Arc<Mutex<Option<Waker>>> = Arc::default();
        let told = Arc::clone(&waker);
        GateFeed {
            pool: Pool::with_return(
                64,
                4,
                Arc::new(move || {
                    if let Some(waker) = told.lock().unwrap().as_ref() {
                        waker.wake();
                    }
                }),
            ),
            sent: 0,
            first,
            count,
            open: Arc::default(),
            asked: Arc::default(),
            waker,
        }
    }

    fn opener(&self) -> impl Fn() + use<> {
        let open = Arc::clone(&self.open);
        let waker = Arc::clone(&self.waker);
        move || {
            open.store(true, Ordering::Release);
            if let Some(waker) = waker.lock().unwrap().as_ref() {
                waker.wake();
            }
        }
    }
}

impl Feed for GateFeed {
    fn feed(&mut self, out: &mut Slots, waker: &Waker) -> Result<bool, ProviderError> {
        self.waker
            .lock()
            .unwrap()
            .get_or_insert_with(|| waker.clone());
        while self.sent < self.count && !out.is_full() {
            if self.sent >= self.first && !self.open.load(Ordering::Acquire) {
                break;
            }
            let Some(mut unit) = self.pool.take() else {
                break;
            };
            unit.set_place(self.sent as i64, 1);
            let _ = out.put(unit);
            self.sent += 1;
        }
        Ok(self.sent < self.count)
    }

    fn asked(&mut self, name: &str, _value: &Value) {
        if name == MARK {
            self.asked.fetch_add(1, Ordering::AcqRel);
            self.open.store(true, Ordering::Release);
        }
    }
}

#[test]
fn a_host_reaches_a_running_stage_with_a_changed_limit_or_a_request() {
    within(60, || {
        let mut chain = Chain::new(Options::default());
        let feed = GateFeed::new(10, 30);
        let let_go = feed.opener();
        let fed = chain.feed(Box::new(feed));
        let a = Waker::new();
        let step = PassStep::new("acme.thing");
        let marks = Arc::clone(&step.marks);
        let first = chain.stage(open(&step, &a, Map::new()), vec![from_feed(fed)], a);
        let record = Record::default();
        chain.drain(from_stage(first), Box::new(record.clone()), 0);
        let running = chain.start().expect("starts");
        spin(|| !(record.seen.lock().unwrap().len() < 11));
        running
            .hold(0, 0, Limit::exactly(TURN, 7u64))
            .expect("turn changes while it runs");
        let refused = running
            .hold(0, 0, Limit::at_most("size", 1))
            .expect_err("size does not");
        assert!(cibucan::error::is_unsupported(&refused));
        running
            .ask(0, 0, MARK, &Value::null())
            .expect("a request it knows");
        let unknown = running
            .ask(0, 0, "acme.unknown", &Value::null())
            .expect_err("a request it does not know");
        assert!(cibucan::error::is_unsupported(&unknown));
        assert!(running.hold(5, 0, Limit::exactly(TURN, 1u64)).is_err());
        let_go();
        let ended = running.wait();
        assert!(matches!(ended, Ended::Finished), "{ended:?}");
        assert_eq!(marks.load(Ordering::Acquire), 1);
        let seen = record.seen.lock().unwrap();
        let change = seen
            .iter()
            .position(|seen| *seen == Seen::Described(Some(7)))
            .expect("the change is in the flow");
        assert_eq!(change, 11, "after the ten units given before it: {seen:?}");
        assert!(matches!(seen[12], Seen::Unit(10, set) if set & flags::CHANGED != 0));
    });
}

#[test]
fn a_request_from_a_step_goes_to_the_stage_before_or_on_to_the_feed() {
    within(60, || {
        // The stage before knows it.
        let mut chain = Chain::new(Options::default());
        let feed = GateFeed::new(10, 30);
        let let_go = feed.opener();
        let fed = chain.feed(Box::new(feed));
        let (a, b) = (Waker::new(), Waker::new());
        let before = PassStep::new("acme.thing");
        let marks = Arc::clone(&before.marks);
        let first = chain.stage(open(&before, &a, Map::new()), vec![from_feed(fed)], a);
        let mut asking = PassStep::new("acme.thing");
        asking.asks_after = Some(5);
        let second = chain.stage(open(&asking, &b, Map::new()), vec![from_stage(first)], b);
        chain.drain(from_stage(second), Box::new(Record::default()), 0);
        let running = chain.start().expect("starts");
        spin(|| !(marks.load(Ordering::Acquire) == 0));
        let_go();
        assert!(matches!(running.wait(), Ended::Finished));

        // Nothing before it but the feed: the feed is asked, and goes on because of it.
        let mut chain = Chain::new(Options::default());
        let feed = GateFeed::new(10, 30);
        let asked = Arc::clone(&feed.asked);
        let fed = chain.feed(Box::new(feed));
        let b = Waker::new();
        let only = chain.stage(open(&asking, &b, Map::new()), vec![from_feed(fed)], b);
        let record = Record::default();
        chain.drain(from_stage(only), Box::new(record.clone()), 0);
        assert!(matches!(
            chain.start().expect("starts").wait(),
            Ended::Finished
        ));
        assert_eq!(asked.load(Ordering::Acquire), 1);
        assert_eq!(record.seen.lock().unwrap().len(), 31);

        // The stage before does not know it: it hands it on, to the feed.
        let mut chain = Chain::new(Options::default());
        let feed = GateFeed::new(10, 30);
        let asked = Arc::clone(&feed.asked);
        let fed = chain.feed(Box::new(feed));
        let (a, b) = (Waker::new(), Waker::new());
        let first = chain.stage(open(&Deaf, &a, Map::new()), vec![from_feed(fed)], a);
        let second = chain.stage(open(&asking, &b, Map::new()), vec![from_stage(first)], b);
        chain.drain(from_stage(second), Box::new(Record::default()), 0);
        assert!(matches!(
            chain.start().expect("starts").wait(),
            Ended::Finished
        ));
        assert_eq!(asked.load(Ordering::Acquire), 1);
    });
}

/// A pass-through that knows no request.
struct Deaf;

struct DeafFlow(cibucan::testing::Queue);

impl cibucan::Flow for DeafFlow {
    fn poll(&mut self) -> u32 {
        self.0.poll()
    }

    fn offer(
        &mut self,
        _input: u32,
        units: &mut cibucan::unit::Batch<'_>,
    ) -> Result<u64, ProviderError> {
        Ok(self.0.offer(units, |unit| unit))
    }

    fn pull(
        &mut self,
        _output: u32,
        units: &mut cibucan::unit::Batch<'_>,
    ) -> Result<u64, ProviderError> {
        Ok(self.0.pull(units))
    }

    fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
        self.0.end();
        Ok(())
    }

    fn outputs(&mut self) -> u32 {
        1
    }

    fn describe(&mut self, _output: u32) -> Result<Map, ProviderError> {
        Ok(Map::new())
    }

    fn cancel(&mut self) {
        self.0.clear();
    }
}

impl Step for Deaf {
    fn edges(&self) -> Result<cibucan::Edges, ProviderError> {
        PassStep::new("acme.thing").edges()
    }

    fn open(
        &self,
        _open: Open,
        signal: cibucan::guatiao::library::Object<dyn cibucan::Signal>,
    ) -> Result<cibucan::guatiao::library::Object<dyn cibucan::Run>, ProviderError> {
        Ok(cibucan::into_run(DeafFlow(cibucan::testing::Queue::new(
            8, signal,
        ))))
    }
}

#[test]
fn what_a_step_holds_comes_out_after_its_input_ends_and_before_it_ends() {
    within(60, || {
        let hold = HoldStep {
            form: "acme.thing".to_string(),
            room: 8,
        };
        let mut run = RunHandle::new(
            hold.open(
                Open {
                    edges: vec!["hold".to_string()],
                    inputs: vec![Described::new("acme.thing")],
                    ..Open::default()
                },
                cibucan::flow::no_signal(),
            )
            .expect("opens"),
        );
        let pool = Pool::new(8, 4);
        let mut slots = Slots::new(8);
        for place in [3, 0, 2, 1] {
            let mut unit = pool.take().expect("a unit");
            unit.set_place(place, 1);
            let _ = slots.put(unit);
        }
        assert_eq!(run.offer(0, &mut slots).expect("offered").count, 4);
        let nothing_yet = run.pull(0, &mut slots).expect("pulled");
        assert_eq!(
            (nothing_yet.count, nothing_yet.ended),
            (0, false),
            "nothing yet is not ended"
        );
        run.end(0).expect("ended");
        let mut out = Slots::new(2);
        let mut places = Vec::new();
        loop {
            let moved = run.pull(0, &mut out).expect("pulled");
            while let Some(unit) = out.take() {
                places.push(unit.start());
            }
            if moved.ended {
                break;
            }
            assert!(
                moved.count > 0,
                "after its end it gives what it holds, or says it ended"
            );
        }
        assert_eq!(places, [0, 1, 2, 3]);
        let after = run.pull(0, &mut out).expect("pulled");
        assert_eq!((after.count, after.ended), (0, true));
        assert_eq!(pool.out(), 0);
    });
}

#[test]
fn a_step_asked_to_give_what_it_holds_gives_it_without_ending() {
    within(60, || {
        let mut chain = Chain::new(Options::default());
        let feed = GateFeed::new(5, 10);
        let let_go = feed.opener();
        let fed = chain.feed(Box::new(feed));
        let a = Waker::new();
        let hold = HoldStep {
            form: "acme.thing".to_string(),
            room: 16,
        };
        let run = hold
            .open(
                Open {
                    edges: vec!["hold".to_string()],
                    inputs: vec![Described::new("acme.thing")],
                    ..Open::default()
                },
                a.signal(),
            )
            .expect("opens");
        let first = chain.stage(run, vec![from_feed(fed)], a);
        let record = Record::default();
        chain.drain(from_stage(first), Box::new(record.clone()), 0);
        let running = chain.start().expect("starts");
        let units = |record: &Record| {
            record
                .seen
                .lock()
                .unwrap()
                .iter()
                .filter(|seen| matches!(seen, Seen::Unit(..)))
                .count()
        };
        // Its input has not ended: what it holds comes out only when asked, as often as it is asked.
        spin(|| {
            running
                .ask(0, 0, cibucan::model::request::GIVE_HELD, &Value::null())
                .expect("a request it knows");
            units(&record) >= 5
        });
        let_go();
        let ended = running.wait();
        assert!(matches!(ended, Ended::Finished), "{ended:?}");
        let seen = record.seen.lock().unwrap();
        let places: Vec<i64> = seen
            .iter()
            .filter_map(|seen| match seen {
                Seen::Unit(place, _) => Some(*place),
                Seen::Described(_) => None,
            })
            .collect();
        assert_eq!(places.len(), 10, "{seen:?}");
        let mut first: Vec<i64> = places[..5].to_vec();
        first.sort_unstable();
        assert_eq!(first, [0, 1, 2, 3, 4], "the five held before the ask");
    });
}

fn map_with(key: &str, value: impl Into<Value>) -> Map {
    let mut map = Map::new();
    map.set(key, value);
    map
}

/// Waits until `done` answers true, failing the test after a minute rather than hanging it.
fn spin(done: impl Fn() -> bool) {
    // Under Miri, time passes by instructions run: a minute of it is much longer.
    let minute = if cfg!(miri) { 6_000 } else { 60 };
    let deadline = std::time::Instant::now() + core::time::Duration::from_secs(minute);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "waited too long");
        std::thread::yield_now();
    }
}

fn things(count: i64) -> Vec<Unit> {
    (0..count)
        .map(|place| {
            let mut unit = cibucan::unit::unit_of_vec(vec![place as u8; 4]);
            unit.set_place(place, 1);
            unit
        })
        .collect()
}

fn open_edge(edge: &str) -> Open {
    Open {
        edges: vec![edge.to_string()],
        inputs: vec![Described::new("acme.thing")],
        ..Open::default()
    }
}

#[test]
fn the_cores_own_steps_pass_the_suite() {
    within(60, || {
        let input = || things(6);
        let mut alone = PassStep::new("acme.thing");
        alone.alone = true;
        let mut asks = PassStep::new("acme.thing");
        asks.asks_after = Some(2);
        for step in [PassStep::new("acme.thing"), changing(3), alone, asks] {
            cibucan::testing::suite(&step, &open_edge("pass"), &input).expect("passes");
        }
        let hold = HoldStep {
            form: "acme.thing".to_string(),
            room: 8,
        };
        cibucan::testing::suite(&hold, &open_edge("hold"), &input).expect("passes");
    });
}

/// Holds what it takes and, once its input ends, says it ended without giving it: "finished" for "nothing yet".
struct Hasty {
    held: Vec<Unit>,
    ended: bool,
}

impl cibucan::Flow for Hasty {
    fn poll(&mut self) -> u32 {
        if self.ended {
            cibucan::readiness::ENDED
        } else {
            cibucan::readiness::ROOM
        }
    }

    fn offer(
        &mut self,
        _input: u32,
        units: &mut cibucan::unit::Batch<'_>,
    ) -> Result<u64, ProviderError> {
        let mut count = 0;
        for at in 0..units.capacity() {
            let Some(unit) = units.take(at) else { break };
            self.held.push(unit);
            count += 1;
        }
        Ok(count)
    }

    fn pull(
        &mut self,
        _output: u32,
        _units: &mut cibucan::unit::Batch<'_>,
    ) -> Result<u64, ProviderError> {
        if self.ended {
            self.held.clear();
            return Ok(cibucan::moved::ENDED);
        }
        Ok(0)
    }

    fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
        self.ended = true;
        Ok(())
    }

    fn outputs(&mut self) -> u32 {
        1
    }

    fn describe(&mut self, _output: u32) -> Result<Map, ProviderError> {
        Ok(Map::new())
    }

    fn cancel(&mut self) {
        self.held.clear();
    }
}

struct HastyStep;

impl Step for HastyStep {
    fn edges(&self) -> Result<cibucan::Edges, ProviderError> {
        HoldStep {
            form: "acme.thing".to_string(),
            room: 1,
        }
        .edges()
    }

    fn open(
        &self,
        _open: Open,
        _signal: cibucan::guatiao::library::Object<dyn cibucan::Signal>,
    ) -> Result<cibucan::guatiao::library::Object<dyn cibucan::Run>, ProviderError> {
        Ok(cibucan::into_run(Hasty {
            held: Vec::new(),
            ended: false,
        }))
    }
}

#[test]
fn the_suite_refuses_a_step_that_ends_before_giving_what_it_holds() {
    within(60, || {
        let failed = cibucan::testing::suite(&HastyStep, &open_edge("hold"), &|| things(3))
            .expect_err("refused");
        assert!(failed.contains("gave nothing"), "{failed}");
    });
}

/// Gives each unit in one of its own two buffers, and stops while both are out: a device's surfaces.
struct Bounded {
    taken: alloc::collections::VecDeque<Unit>,
    pool: Pool,
    ended: bool,
    signal: Arc<cibucan::guatiao::library::Object<dyn cibucan::Signal>>,
}

impl cibucan::Flow for Bounded {
    fn poll(&mut self) -> u32 {
        match (self.taken.is_empty(), self.ended) {
            (false, _) => cibucan::readiness::OUTPUT,
            (true, true) => cibucan::readiness::OUTPUT | cibucan::readiness::ENDED,
            (true, false) => cibucan::readiness::ROOM,
        }
    }

    fn offer(
        &mut self,
        _input: u32,
        units: &mut cibucan::unit::Batch<'_>,
    ) -> Result<u64, ProviderError> {
        if self.taken.len() >= 2 {
            return Ok(cibucan::moved::FULL);
        }
        let Some(unit) = units.take(0) else {
            return Ok(0);
        };
        self.taken.push_back(unit);
        Ok(1)
    }

    fn pull(
        &mut self,
        _output: u32,
        units: &mut cibucan::unit::Batch<'_>,
    ) -> Result<u64, ProviderError> {
        if self.taken.is_empty() {
            return Ok(if self.ended { cibucan::moved::ENDED } else { 0 });
        }
        let Some(mut own) = self.pool.take() else {
            return Ok(0);
        };
        let from = self.taken.pop_front().expect("one is there");
        own.set_place(from.start(), from.length());
        units.put(own).expect("room");
        self.signal.wake();
        Ok(1)
    }

    fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
        self.ended = true;
        self.signal.wake();
        Ok(())
    }

    fn outputs(&mut self) -> u32 {
        1
    }

    fn describe(&mut self, _output: u32) -> Result<Map, ProviderError> {
        Ok(Map::new())
    }

    fn cancel(&mut self) {
        self.taken.clear();
        self.ended = true;
    }
}

struct BoundedStep;

impl Step for BoundedStep {
    fn edges(&self) -> Result<cibucan::Edges, ProviderError> {
        HoldStep {
            form: "acme.thing".to_string(),
            room: 2,
        }
        .edges()
    }

    fn open(
        &self,
        _open: Open,
        signal: cibucan::guatiao::library::Object<dyn cibucan::Signal>,
    ) -> Result<cibucan::guatiao::library::Object<dyn cibucan::Run>, ProviderError> {
        let signal = Arc::new(signal);
        let told = Arc::clone(&signal);
        Ok(cibucan::into_run(Bounded {
            taken: alloc::collections::VecDeque::new(),
            pool: Pool::with_return(2, 4, Arc::new(move || told.wake())),
            ended: false,
            signal,
        }))
    }
}

#[test]
fn the_suite_passes_a_step_that_stops_while_its_units_are_held() {
    within(120, || {
        cibucan::testing::suite(&BoundedStep, &open_edge("hold"), &|| things(8)).expect("passes");
    });
}

/// A run that hands on the first `left` units it is offered and then fails with `why`, or that hands on all of them
/// and fails with `why` when its input ends. Without a `why` it ends there, as a step that has all it wants.
struct Stops {
    units: alloc::collections::VecDeque<Unit>,
    left: u64,
    ended: bool,
    why: Option<fn(&str) -> ProviderError>,
}

impl cibucan::Flow for Stops {
    fn poll(&mut self) -> u32 {
        let mut bits = 0;
        if !self.units.is_empty() || self.left == 0 || self.ended {
            bits |= cibucan::kinds::readiness::OUTPUT;
        }
        if self.left > 0 && !self.ended {
            bits |= cibucan::kinds::readiness::ROOM;
        }
        bits
    }

    fn offer(
        &mut self,
        _input: u32,
        units: &mut cibucan::unit::Batch<'_>,
    ) -> Result<u64, ProviderError> {
        let mut count = 0;
        for at in 0..units.capacity() {
            if self.left == 0 {
                break;
            }
            if let Some(unit) = units.take(at) {
                self.units.push_back(unit);
                self.left -= 1;
                count += 1;
            }
        }
        let full = if self.left == 0 {
            cibucan::kinds::moved::FULL
        } else {
            0
        };
        Ok(count | full)
    }

    fn pull(
        &mut self,
        _output: u32,
        units: &mut cibucan::unit::Batch<'_>,
    ) -> Result<u64, ProviderError> {
        if self.units.is_empty() && (self.left == 0 || self.ended) {
            return match self.why {
                Some(why) => Err(why("it stops here")),
                None => Ok(cibucan::kinds::moved::ENDED),
            };
        }
        let mut count = 0;
        for at in 0..units.capacity() {
            if units.is_filled(at) {
                continue;
            }
            let Some(unit) = self.units.pop_front() else {
                break;
            };
            if let Err(unit) = units.put_at(at, unit) {
                self.units.push_front(unit);
                break;
            }
            count += 1;
        }
        Ok(count)
    }

    fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
        self.ended = true;
        Ok(())
    }

    fn outputs(&mut self) -> u32 {
        1
    }

    fn describe(&mut self, _output: u32) -> Result<Map, ProviderError> {
        Ok(Map::new())
    }

    fn cancel(&mut self) {
        self.units.clear();
    }
}

fn stops(
    after: u64,
    why: impl Into<Option<fn(&str) -> ProviderError>>,
) -> cibucan::guatiao::library::Object<dyn cibucan::Run> {
    cibucan::into_run(Stops {
        units: alloc::collections::VecDeque::new(),
        left: after,
        ended: false,
        why: why.into(),
    })
}

#[test]
fn what_was_made_before_a_clock_went_back_reaches_the_drain_first() {
    within(60, || {
        // The stage after the one that stops holds everything until its input ends; in the second round it fails at
        // that end instead, which does not hide why the chain ends.
        for fails_later in [false, true] {
            let mut chain = Chain::new(Options {
                depth: 2,
                batch: 2,
                live: false,
            });
            // A feed with no end, with buffers for every unit the second stage may hold.
            let feed = PoolFeed::new(32, 4, u64::MAX);
            let out = feed.out();
            let fed = chain.feed(Box::new(feed));
            let first = chain.stage(
                stops(20, cibucan::error::clock_went_back as fn(&str) -> _),
                vec![from_feed(fed)],
                Waker::new(),
            );
            let waker = Waker::new();
            let second = if fails_later {
                stops(u64::MAX, cibucan::error::internal as fn(&str) -> _)
            } else {
                let hold = HoldStep {
                    form: "acme.thing".to_string(),
                    room: 32,
                };
                hold.open(open_edge("hold"), waker.signal()).expect("opens")
            };
            let second = chain.stage(second, vec![from_stage(first)], waker);
            let gate = Arc::new(AtomicBool::new(false));
            let record = Record {
                gate: Some(Arc::clone(&gate)),
                ..Record::default()
            };
            chain.drain(from_stage(second), Box::new(record.clone()), 0);
            let running = chain.start().expect("started");
            // A reader that is slow to begin with.
            std::thread::sleep(core::time::Duration::from_millis(100));
            gate.store(true, Ordering::Release);
            match running.wait() {
                Ended::Failed { stage, error, .. } => {
                    assert_eq!(stage, Some(first as usize));
                    assert!(cibucan::error::is_clock_went_back(&error), "{error:?}");
                }
                other => panic!("{other:?}"),
            }
            let places: Vec<i64> = record
                .seen
                .lock()
                .unwrap()
                .iter()
                .filter_map(|seen| match seen {
                    Seen::Unit(place, _) => Some(*place),
                    Seen::Described(_) => None,
                })
                .collect();
            assert_eq!(places, (0..20).collect::<Vec<_>>());
            assert_eq!(out(), 0, "every unit was given back");
        }
    });
}

#[test]
fn a_step_that_ends_before_its_input_lets_go_of_what_feeds_it() {
    within(60, || {
        let mut chain = Chain::new(Options {
            depth: 2,
            batch: 2,
            live: false,
        });
        // A feed with no end, through a step that would hand all of it on.
        let feed = PoolFeed::new(32, 4, u64::MAX);
        let out = feed.out();
        let fed = chain.feed(Box::new(feed));
        let before = chain.stage(stops(u64::MAX, None), vec![from_feed(fed)], Waker::new());
        let enough = chain.stage(stops(5, None), vec![from_stage(before)], Waker::new());
        let record = Record::default();
        chain.drain(from_stage(enough), Box::new(record.clone()), 0);
        let ended = chain.start().expect("started").wait();
        assert!(matches!(ended, Ended::Finished), "{ended:?}");
        let units = record.seen.lock().unwrap();
        let units = units.iter().filter(|seen| matches!(seen, Seen::Unit(..)));
        assert_eq!(units.count(), 5);
        assert_eq!(out(), 0, "every unit was given back");
    });
}
