//! No allocation per unit once a flow runs, counted by this test's own allocator: units of memory from a pool, moved
//! in batches through runs, driven by hand and by the runner's threads.
//!
//! The allocator counts every allocation of this process's Rust code; a plugin library has an allocator of its own,
//! so the steps here are linked in, where every allocation they make is seen.

// The one place outside the core with `unsafe`: a counting allocator must implement `GlobalAlloc`.
#![allow(unsafe_code)]

use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicU64, Ordering};
use std::alloc::System;

use cibucan::guatiao::Map;
use cibucan::run::{Chain, Ended, Options, Waker};
use cibucan::testing::{CountingDrain, PassFlow, PoolFeed};
use cibucan::unit::{Pool, Slots};
use cibucan::{RunHandle, Source, into_run};

struct Counting;

static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);

std::thread_local! {
    /// Allocations made by this thread: the test harness reports on threads of its own meanwhile.
    static MINE: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
}

/// Held by each test: the count is the whole process's, so the tests here run one at a time.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

// SAFETY: every call is passed to the system allocator unchanged; only a count is kept.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        let _ = MINE.try_with(|mine| mine.set(mine.get() + 1));
        // SAFETY: the caller's promises are the system allocator's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: as above.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        let _ = MINE.try_with(|mine| mine.set(mine.get() + 1));
        // SAFETY: as above.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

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

/// Runs `units` units through two pass-through stages on the runner's threads, the first changing its description
/// after 50 units (the same place in every run: what a change costs depends on where it lands, never on the units
/// after it), in a flow of units that stand alone, `live` or not; answers the allocations made.
fn on_threads(units: u64, live: bool) -> u64 {
    let before = allocations();
    let feed = PoolFeed::new(32, 64, units);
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
    let drain = CountingDrain::default();
    chain.drain(
        Source {
            stage: Some(second),
            at: 0,
        },
        Box::new(drain.clone()),
        0,
    );
    let running = chain.start().expect("starts");
    let drops = running.drops();
    let ended = running.wait();
    assert!(matches!(ended, Ended::Finished), "{ended:?}");
    assert_eq!(drain.units.load(Ordering::Acquire) + drops.total(), units);
    assert_eq!(out(), 0, "every buffer is back");
    allocations() - before
}

#[test]
fn a_chain_on_threads_allocates_the_same_for_a_hundred_units_as_for_twenty_thousand() {
    cibucan::testing::within(300, || {
        let _alone = ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Setting up a chain allocates (threads, queues, slots), and so does a change of description, once: that
        // much, and not one more for each unit, whether a live chain drops or not.
        for live in [false, true] {
            // The count is the process's: the harness may allocate meanwhile (another test's report), which only
            // adds. The least of three runs is the chain's own.
            let _ = on_threads(100, live);
            let few = (0..3).map(|_| on_threads(100, live)).min().unwrap_or(0);
            let many = (0..3).map(|_| on_threads(20_000, live)).min().unwrap_or(0);
            assert!(
                many <= few + 8,
                "{few} allocations for 100 units against {many} for 20000, live {live}: allocation per unit"
            );
        }
    });
}
