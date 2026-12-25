//! The time one, two and four pass-through steps add per unit across a plugin boundary, for 64-byte units in
//! batches and for 1080p and 4K planar pictures, beside a plain function call and a copy of the same bytes. Every
//! unit carries an order apart from its start and a 32-byte detail. Then what a tee costs a unit: a share (another
//! read-only unit on the same buffer, and both given back) against the copy made when an owner cannot share.
//!
//! Each call is timed by itself: one timer never spans two calls. A round offers a batch to the first step, pulls it,
//! offers it to the next, and so on; each offer and each pull is a stage of its own, and what a unit costs is the
//! sum of the stages' medians over the units in a batch. The timer's own cost is measured and shown, not subtracted.
//!
//! Last, the time from feed to drain of one 64-byte unit at a time through one and two steps: driven inline on this
//! thread through `RunHandle`, and through `Chain`, a thread for the feed, each stage and the drain, each waking the
//! next. p50 and p99 of each unit's trip.
//!
//! `cargo bench -p cibucan-benches --bench pass` after a workspace build in the same profile, so the plugin library
//! is beside it.

extern crate alloc;

use alloc::sync::Arc;
use core::hint::black_box;
use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use cibucan::guatiao::library::ProviderError;
use cibucan::model::{Described, Open};
use cibucan::run::{Chain, Drain, Ended, Feed, Gone, Options, Waker};
use cibucan::unit::{Pool, Slots, Unit};
use cibucan::{RunHandle, Source, Step};

const ROUNDS: usize = 2_000;
/// The bytes of each unit's detail.
const DETAIL: usize = 32;
/// Shares timed at once, so the timer's tick is divided among them.
const SHARES: usize = 16;

/// The nanoseconds of each call of one stage, kept in memory made before timing.
struct Times(Vec<u64>);

impl Times {
    fn new() -> Times {
        Times(Vec::with_capacity(ROUNDS))
    }

    fn time<T>(&mut self, call: impl FnOnce() -> T) -> T {
        let began = Instant::now();
        let answer = call();
        let took = began.elapsed().as_nanos() as u64;
        if self.0.len() < self.0.capacity() {
            self.0.push(took);
        }
        answer
    }

    fn quantile(&self, at: f64) -> u64 {
        let mut sorted = self.0.clone();
        sorted.sort_unstable();
        sorted
            .get(((sorted.len() as f64 - 1.0) * at) as usize)
            .copied()
            .unwrap_or(0)
    }
}

struct Case {
    name: &'static str,
    size: usize,
    batch: usize,
    parts: usize,
}

fn open(step: &Arc<dyn Step>) -> RunHandle {
    let open = Open {
        edges: vec!["pass".to_string()],
        inputs: vec![Described::new("bench.unit")],
        ..Open::default()
    };
    RunHandle::new(step.open(open, cibucan::flow::no_signal()).expect("opens"))
}

/// One case through `depth` steps: each stage's median and 99th percentile per call, and the sum of medians per
/// unit, in nanoseconds.
fn through(step: &Arc<dyn Step>, case: &Case, depth: usize) -> (Vec<(String, u64, u64)>, f64) {
    let pool = Pool::with_detail(case.batch * 3, case.size, DETAIL);
    let mut runs: Vec<RunHandle> = (0..depth).map(|_| open(step)).collect();
    let mut slots: Vec<Slots> = (0..=depth).map(|_| Slots::new(case.batch)).collect();
    let mut offers: Vec<Times> = (0..depth).map(|_| Times::new()).collect();
    let mut pulls: Vec<Times> = (0..depth).map(|_| Times::new()).collect();
    for round in 0..ROUNDS + 50 {
        while !slots[0].is_full() {
            let Some(mut unit) = pool.take() else { break };
            unit.set_len(0, case.size as u64);
            unit.set_stride(0, case.size as u64 / case.parts.max(1) as u64);
            unit.set_place(round as i64, 1);
            unit.set_order(round as i64 - 1);
            if let Some(detail) = unit.detail_mut() {
                detail[0] = round as u8;
            }
            slots[0].put(unit).expect("room");
        }
        let timing = round >= 50;
        for at in 0..depth {
            let (head, tail) = slots.split_at_mut(at + 1);
            let (into, from) = (&mut head[at], &mut tail[0]);
            let run = &mut runs[at];
            if timing {
                offers[at].time(|| run.offer(0, into)).expect("taken");
                pulls[at].time(|| run.pull(0, from)).expect("pulled");
            } else {
                run.offer(0, into).expect("taken");
                run.pull(0, from).expect("pulled");
            }
        }
        while let Some(unit) = slots[depth].take() {
            drop(black_box(unit));
        }
    }
    let mut stages = Vec::new();
    let mut per_unit = 0.0;
    for at in 0..depth {
        for (what, times) in [("offer", &offers[at]), ("pull", &pulls[at])] {
            let (p50, p99) = (times.quantile(0.5), times.quantile(0.99));
            per_unit += p50 as f64 / case.batch as f64;
            stages.push((format!("{what} {}", at + 1), p50, p99));
        }
    }
    (stages, per_unit)
}

/// Units a trip from feed to drain is timed for, after as many again to warm.
const TRIPS: u64 = 2_000;

/// The feed's side of one unit in flight: units back at the drain, and the feed's waker.
#[derive(Clone, Default)]
struct InFlight {
    back: Arc<AtomicU64>,
    waiting: Arc<Mutex<Option<Waker>>>,
    times: Arc<Mutex<Vec<u64>>>,
}

/// Puts one unit in at a time, stamped with the nanoseconds since `base`, once the one before reached the drain.
struct Ping {
    pool: Pool,
    base: Instant,
    sent: u64,
    flight: InFlight,
}

impl Feed for Ping {
    fn feed(&mut self, out: &mut Slots, waker: &Waker) -> Result<bool, ProviderError> {
        if self.sent >= 2 * TRIPS {
            return Ok(false);
        }
        *self
            .flight
            .waiting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(waker.clone());
        if self.flight.back.load(Ordering::Acquire) < self.sent {
            return Ok(true);
        }
        let Some(mut unit) = self.pool.take() else {
            return Ok(true);
        };
        unit.set_len(0, 64);
        unit.set_place(self.base.elapsed().as_nanos() as i64, 1);
        let _ = out.put(unit);
        self.sent += 1;
        Ok(self.sent < 2 * TRIPS)
    }
}

/// Times each unit's trip from its stamp, gives it back and wakes the feed.
struct Pong {
    base: Instant,
    flight: InFlight,
}

impl Drain for Pong {
    fn take(&mut self, _output: u32, unit: Unit) -> Result<(), Gone> {
        let took = self.base.elapsed().as_nanos() as i64 - unit.start();
        drop(unit);
        let back = self.flight.back.fetch_add(1, Ordering::AcqRel);
        if back >= TRIPS
            && let Ok(mut times) = self.flight.times.lock()
            && times.len() < times.capacity()
        {
            times.push(took as u64);
        }
        if let Some(waker) = self
            .flight
            .waiting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            waker.wake();
        }
        Ok(())
    }
}

fn quantiles(times: &mut [u64]) -> (u64, u64) {
    times.sort_unstable();
    let at = |q: f64| times[((times.len() as f64 - 1.0) * q) as usize];
    (at(0.5), at(0.99))
}

/// One unit at a time through `depth` steps on threads of a `Chain`: p50 and p99 of a trip, in nanoseconds.
fn through_chain(step: &Arc<dyn Step>, depth: usize) -> (u64, u64) {
    let flight = InFlight {
        times: Arc::new(Mutex::new(Vec::with_capacity(TRIPS as usize))),
        ..InFlight::default()
    };
    let base = Instant::now();
    let mut chain = Chain::new(Options {
        depth: 1,
        batch: 1,
        live: false,
    });
    let fed = chain.feed(Box::new(Ping {
        pool: Pool::new(2, 64),
        base,
        sent: 0,
        flight: flight.clone(),
    }));
    let mut source = Source {
        stage: None,
        at: fed,
    };
    for _ in 0..depth {
        let waker = Waker::new();
        let open = Open {
            edges: vec!["pass".to_string()],
            inputs: vec![Described::new("bench.unit")],
            ..Open::default()
        };
        let run = step.open(open, waker.signal()).expect("opens");
        let stage = chain.stage(run, vec![source], waker);
        source = Source {
            stage: Some(stage),
            at: 0,
        };
    }
    chain.drain(
        source,
        Box::new(Pong {
            base,
            flight: flight.clone(),
        }),
        0,
    );
    let ended = chain.start().expect("starts").wait();
    assert!(matches!(ended, Ended::Finished), "{ended:?}");
    let mut times = flight
        .times
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    quantiles(&mut times)
}

/// One unit at a time through `depth` steps driven inline on this thread: p50 and p99 of a trip, in nanoseconds.
fn through_inline(step: &Arc<dyn Step>, depth: usize) -> (u64, u64) {
    let pool = Pool::new(2, 64);
    let mut runs: Vec<RunHandle> = (0..depth).map(|_| open(step)).collect();
    let mut slots: Vec<Slots> = (0..=depth).map(|_| Slots::new(1)).collect();
    let mut times = Vec::with_capacity(TRIPS as usize);
    for trip in 0..2 * TRIPS {
        let began = Instant::now();
        let mut unit = pool.take().expect("a buffer");
        unit.set_len(0, 64);
        slots[0].put(unit).expect("room");
        for at in 0..depth {
            let (head, tail) = slots.split_at_mut(at + 1);
            runs[at].offer(0, &mut head[at]).expect("taken");
            runs[at].pull(0, &mut tail[0]).expect("pulled");
        }
        let unit = slots[depth].take().expect("through");
        drop(black_box(unit));
        if trip >= TRIPS {
            times.push(began.elapsed().as_nanos() as u64);
        }
    }
    quantiles(&mut times)
}

#[inline(never)]
fn plain(unit: Unit) -> Unit {
    black_box(unit)
}

fn main() {
    let registry = cibucan_proofs::load(&["cibucan_test_pass"]);
    let step = cibucan_proofs::step(&registry, "test_pass");
    let cases = [
        Case {
            name: "64 B, batches of 16",
            size: 64,
            batch: 16,
            parts: 1,
        },
        Case {
            name: "64 B, one at a time",
            size: 64,
            batch: 1,
            parts: 1,
        },
        Case {
            name: "1080p planar (3 110 400 B)",
            size: 1920 * 1080 * 3 / 2,
            batch: 1,
            parts: 3,
        },
        Case {
            name: "4K planar (12 441 600 B)",
            size: 3840 * 2160 * 3 / 2,
            batch: 1,
            parts: 3,
        },
    ];
    let mut timer = Times::new();
    for _ in 0..ROUNDS {
        timer.time(|| ());
    }
    println!(
        "timer alone: p50 {} ns, p99 {} ns",
        timer.quantile(0.5),
        timer.quantile(0.99)
    );
    for case in &cases {
        println!("\n## {}", case.name);
        let pool = Pool::new(2, case.size);
        let mut calls = Times::new();
        for _ in 0..ROUNDS {
            let unit = pool.take().expect("a buffer");
            let unit = calls.time(|| plain(unit));
            drop(unit);
        }
        println!(
            "plain call: p50 {} ns, p99 {} ns per unit",
            calls.quantile(0.5),
            calls.quantile(0.99)
        );
        let from = vec![7u8; case.size];
        let mut to = vec![0u8; case.size];
        let mut copies = Times::new();
        for _ in 0..ROUNDS.min(500) {
            copies.time(|| to.copy_from_slice(black_box(&from)));
        }
        black_box(&to);
        println!(
            "memory copy: p50 {} ns, p99 {} ns per unit",
            copies.quantile(0.5),
            copies.quantile(0.99)
        );
        let pool = Pool::with_detail(1, case.size, DETAIL);
        let mut shares = Times::new();
        let mut held: Vec<Unit> = Vec::with_capacity(SHARES);
        for _ in 0..ROUNDS {
            let mut unit = pool.take().expect("a buffer");
            unit.set_len(0, case.size as u64);
            shares.time(|| {
                for _ in 0..SHARES {
                    held.push(unit.share().expect("a pool shares"));
                }
                held.clear();
            });
            drop(unit);
        }
        println!(
            "share and give back: p50 {:.1} ns, p99 {:.1} ns per share",
            shares.quantile(0.5) as f64 / SHARES as f64,
            shares.quantile(0.99) as f64 / SHARES as f64
        );
        let mut copied = Times::new();
        for _ in 0..ROUNDS.min(200) {
            let mut unit = pool.take().expect("a buffer");
            unit.set_len(0, case.size as u64);
            let copy = copied.time(|| unit.copy().expect("memory copies"));
            drop((copy, unit));
        }
        println!(
            "a tee's copy (allocates): p50 {} ns, p99 {} ns per unit",
            copied.quantile(0.5),
            copied.quantile(0.99)
        );
        for depth in [1, 2, 4] {
            let (stages, per_unit) = through(&step, case, depth);
            let each: Vec<String> = stages
                .iter()
                .map(|(name, p50, p99)| format!("{name} {p50}/{p99}"))
                .collect();
            println!(
                "{depth} step(s): {per_unit:.0} ns per unit (sum of medians / batch); per call p50/p99 ns: {}",
                each.join(", ")
            );
        }
    }
    println!("\n## Feed to drain, one 64-byte unit at a time");
    for depth in [1, 2] {
        let (p50, p99) = through_inline(&step, depth);
        println!("{depth} step(s) inline on this thread: p50 {p50} ns, p99 {p99} ns");
        let (p50, p99) = through_chain(&step, depth);
        println!("{depth} step(s) through Chain: p50 {p50} ns, p99 {p99} ns");
    }
    drop(step);
    drop(registry);
}
