//! No allocation per unit once a flow runs, counted by this test's own allocator: units of memory from a pool, moved
//! in batches through runs, driven by hand and by the runner's threads.
//!
//! The allocator counts every allocation of this process's Rust code; a plugin library has an allocator of its own,
//! so the steps here are linked in, where every allocation they make is seen.

// The one place outside the core with `unsafe`: a counting allocator must implement `GlobalAlloc`.
#![allow(unsafe_code)]

extern crate alloc;

use alloc::sync::Arc;
use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicU64, Ordering};
use std::alloc::System;
use std::sync::Mutex;

use cibucan::guatiao::Map;
use cibucan::guatiao::library::ProviderError;
use cibucan::run::{Chain, Drain, Ended, Feed, Gone, Options, Waker};
use cibucan::testing::{PassFlow, PoolFeed};
use cibucan::unit::{Pool, Slots, Unit};
use cibucan::{RunHandle, Source, into_run};

struct Counting;

static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);

std::thread_local! {
    /// Allocations made by this thread: the test harness reports on threads of its own meanwhile.
    static MINE: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
    /// Whether this thread's are left out of [`ALLOCATIONS`]: a test's own, which starts a chain and waits for it.
    static APART: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

/// Held by each test: the count is the whole process's, so the tests here run one at a time.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

// SAFETY: every call is passed to the system allocator unchanged; only a count is kept.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        counted();
        // SAFETY: the caller's promises are the system allocator's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: as above.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        counted();
        // SAFETY: as above.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// Counts an allocation of this thread.
fn counted() {
    let _ = MINE.try_with(|mine| mine.set(mine.get() + 1));
    if !APART.try_with(core::cell::Cell::get).unwrap_or(false) {
        ALLOCATIONS.fetch_add(1, Ordering::SeqCst);
    }
}

fn allocations() -> u64 {
    ALLOCATIONS.load(Ordering::SeqCst)
}

fn mine() -> u64 {
    MINE.with(core::cell::Cell::get)
}

/// Moves `units` units of `size` bytes through two pass-through runs by hand, `batch` at a time.
fn by_hand(
    runs: &mut [RunHandle; 2],
    pool: &Pool,
    slots: &mut [Slots; 3],
    units: usize,
    batch: usize,
) {
    let mut sent = 0;
    let mut out = 0;
    while out < units {
        while sent < units && slots[0].filled() < batch {
            let Some(mut unit) = pool.take() else { break };
            unit.set_len(0, pool.size() as u64);
            unit.set_place(sent as i64, 1);
            slots[0].put(unit).expect("room");
            sent += 1;
        }
        let [first, second] = runs;
        let [into, between, from] = slots;
        first.offer(0, into).expect("taken");
        first.pull(0, between).expect("pulled");
        second.offer(0, between).expect("taken");
        second.pull(0, from).expect("pulled");
        while let Some(unit) = from.take() {
            drop(unit);
            out += 1;
        }
    }
}

#[test]
fn a_running_flow_allocates_nothing_per_unit_by_hand_in_memory_and_in_batches() {
    let _alone = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for (size, batch) in [(64usize, 16usize), (64, 1), (1920 * 1080 * 3 / 2, 2)] {
        let pool = Pool::new(batch * 4, size);
        let mut runs = [
            RunHandle::new(into_run(PassFlow::new(
                Map::new(),
                batch * 2,
                cibucan::flow::no_signal(),
            ))),
            RunHandle::new(into_run(PassFlow::new(
                Map::new(),
                batch * 2,
                cibucan::flow::no_signal(),
            ))),
        ];
        let mut slots = [Slots::new(batch), Slots::new(batch), Slots::new(batch)];
        by_hand(&mut runs, &pool, &mut slots, 64, batch);
        let before = mine();
        by_hand(&mut runs, &pool, &mut slots, 10_000, batch);
        let made = mine() - before;
        assert_eq!(
            made, 0,
            "{made} allocations for 10000 units of {size} bytes in batches of {batch}"
        );
        assert_eq!(pool.out(), 0);
    }
}

/// Units a [`Steady`] drain takes after the change, at the least.
const ENOUGH: u64 = 10_000;

/// What a chain's two ends saw.
#[derive(Debug, Default)]
struct Seen {
    /// Units sent.
    sent: AtomicU64,
    /// Units taken in all, and after the change of description.
    taken: AtomicU64,
    after_the_change: AtomicU64,
    /// Allocations made when the first unit after the change came, and when the last one counted did.
    before: AtomicU64,
    after: AtomicU64,
    /// Woken when a unit is taken.
    feed: Mutex<Option<Waker>>,
}

/// Units in one burst: more than a queue holds, so a live chain may drop some.
const BURST: u64 = 32;

/// Units until the drain took [`ENOUGH`], in bursts, each begun once the drain took one since the last began. How many
/// a live chain drops depends on time; that the newest comes through does not.
struct Bursts {
    feed: PoolFeed,
    seen: Arc<Seen>,
    /// Units left of this burst, and how many were taken when it began.
    left: u64,
    taken: Option<u64>,
}

impl Feed for Bursts {
    fn feed(&mut self, out: &mut Slots, waker: &Waker) -> Result<bool, ProviderError> {
        if self.seen.after_the_change.load(Ordering::Acquire) >= ENOUGH {
            return Ok(false);
        }
        if self.left == 0 {
            self.seen
                .feed
                .lock()
                .expect("whole")
                .get_or_insert_with(|| waker.clone());
            let taken = self.seen.taken.load(Ordering::Acquire);
            if self.taken == Some(taken) {
                return Ok(true);
            }
            self.taken = Some(taken);
            self.left = BURST;
        }
        let had = out.filled();
        let more = self.feed.feed(out, waker)?;
        let sent = (out.filled() - had) as u64;
        self.left = self.left.saturating_sub(sent);
        self.seen.sent.fetch_add(sent, Ordering::AcqRel);
        Ok(more)
    }
}

/// A drain that reads the count of allocations from the unit after the change on. A description reaches it after
/// every stage has dealt with it, so what is allocated from there on is for units alone. How many passes the two
/// descriptions cost before that depends on time: two with no unit left between them in a queue become one.
struct Steady {
    seen: Arc<Seen>,
    changed: bool,
}

impl Drain for Steady {
    fn take(&mut self, _output: u32, _unit: Unit) -> Result<(), Gone> {
        self.seen.taken.fetch_add(1, Ordering::AcqRel);
        if self.changed {
            let now = allocations();
            match self.seen.after_the_change.fetch_add(1, Ordering::AcqRel) {
                0 => self.seen.before.store(now, Ordering::Release),
                had if had < ENOUGH => self.seen.after.store(now, Ordering::Release),
                _ => {}
            }
        }
        if let Some(feed) = &*self.seen.feed.lock().expect("whole") {
            feed.wake();
        }
        Ok(())
    }

    fn described(&mut self, _output: u32, description: &Map) {
        self.changed |= description.get(cibucan::testing::TURN).is_some();
    }
}

/// Runs units through two pass-through stages on the runner's threads, the first changing its description after 50, in
/// a flow of units that stand alone, `live` or not; answers the allocations made while [`ENOUGH`] units came through
/// after the change.
fn on_threads(live: bool) -> u64 {
    let feed = PoolFeed::new(32, 64, u64::MAX);
    let seen = Arc::new(Seen::default());
    let out = feed.out();
    let mut chain = Chain::new(Options {
        depth: 8,
        batch: 8,
        live,
    });
    let mut alone = Map::new();
    alone.set(cibucan::model::property::ALONE, true);
    let mut changed = alone.clone();
    changed.set(cibucan::testing::TURN, 1_u64);
    let feed = Bursts {
        feed,
        seen: Arc::clone(&seen),
        left: 0,
        taken: None,
    };
    let fed = chain.described_feed(Box::new(feed), alone.clone());
    let (a, b) = (Waker::new(), Waker::new());
    let first = chain.stage(
        into_run(PassFlow::new(alone.clone(), 16, a.signal()).changing(50, changed)),
        vec![Source {
            stage: None,
            at: fed,
        }],
        a,
    );
    let second = chain.stage(
        into_run(PassFlow::new(alone, 16, b.signal())),
        vec![Source {
            stage: Some(first),
            at: 0,
        }],
        b,
    );
    chain.drain(
        Source {
            stage: Some(second),
            at: 0,
        },
        Box::new(Steady {
            seen: Arc::clone(&seen),
            changed: false,
        }),
        0,
    );
    let running = chain.start().expect("starts");
    let drops = running.drops();
    let ended = running.wait();
    assert!(matches!(ended, Ended::Finished), "{ended:?}");
    let read = |count: &AtomicU64| count.load(Ordering::Acquire);
    assert_eq!(read(&seen.taken) + drops.total(), read(&seen.sent));
    assert_eq!(out(), 0, "every buffer is back");
    assert!(read(&seen.after_the_change) >= ENOUGH);
    read(&seen.after) - read(&seen.before)
}

#[test]
fn a_chain_on_threads_allocates_nothing_for_its_units_once_a_change_came_through() {
    cibucan::testing::within(300, || {
        let _alone = ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        APART.with(|apart| apart.set(true));
        // Whether a live chain drops or not.
        for live in [false, true] {
            // The harness may allocate meanwhile (another test's report), which only adds: the least of three runs
            // is the chain's own.
            let runs: Vec<u64> = (0..3).map(|_| on_threads(live)).collect();
            assert_eq!(runs.iter().min(), Some(&0), "live {live}: {runs:?}");
        }
    });
}
