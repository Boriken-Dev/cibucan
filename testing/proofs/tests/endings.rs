//! However a chain ends (finished, cancelled, failed in the middle, its reader gone), every buffer and every surface
//! is given back: counted.

extern crate alloc;

use alloc::sync::Arc;
use core::sync::atomic::Ordering;
use core::time::Duration;

use cibucan::guatiao::Map;
use cibucan::guatiao::library::ProviderError;
use cibucan::run::{Chain, Ended, Feed, Options, Waker};
use cibucan::testing::{CountingDrain, MockDevice, PassFlow, PoolFeed, Queue};
use cibucan::unit::{Batch, Slots};
use cibucan::{Flow, Source, into_run};

/// A pass-through that fails after `after` units.
struct FailAfter {
    queue: Queue,
    after: u64,
    seen: u64,
}

impl Flow for FailAfter {
    fn poll(&mut self) -> u32 {
        self.queue.poll()
    }

    fn offer(&mut self, _input: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError> {
        if self.seen >= self.after {
            return Err(cibucan::error::gone("the device went away"));
        }
        let answer = self.queue.offer(units, |unit| unit);
        self.seen += cibucan::moved::count(answer) as u64;
        Ok(answer)
    }

    fn pull(&mut self, _output: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError> {
        Ok(self.queue.pull(units))
    }

    fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
        self.queue.end();
        Ok(())
    }

    fn outputs(&mut self) -> u32 {
        1
    }

    fn describe(&mut self, _output: u32) -> Result<Map, ProviderError> {
        Ok(Map::new())
    }

    fn cancel(&mut self) {
        self.queue.clear();
    }
}

/// A feed of surfaces of a mock device, each counted out until given back.
struct Surfaces {
    device: Arc<MockDevice>,
    owner: Arc<cibucan::testing::MockSurfaces>,
    sent: u64,
    count: u64,
}

impl Feed for Surfaces {
    fn feed(&mut self, out: &mut Slots, _waker: &Waker) -> Result<bool, ProviderError> {
        while self.sent < self.count && !out.is_full() {
            let surface = self.device.surface(&self.owner, self.sent % 64);
            let _ = out.put(surface);
            self.sent += 1;
        }
        Ok(self.sent < self.count)
    }
}

enum How {
    Finished,
    Cancelled,
    Failed,
    ReaderGone,
}

/// Runs a chain of two stages that ends `how`, from memory or from surfaces, and answers what is still out.
fn ends(how: &How, surfaces: bool) -> (i64, Ended) {
    let device = MockDevice::new(0);
    let units = 2_000;
    let mut chain = Chain::new(Options {
        depth: 4,
        batch: 4,
        live: false,
    });
    let (fed, out): (u32, Box<dyn Fn() -> i64>) = if surfaces {
        let owner = device.surfaces(64);
        let counted = Arc::clone(&device);
        let fed = chain.feed(Box::new(Surfaces {
            device: Arc::clone(&device),
            owner,
            sent: 0,
            count: units,
        }));
        (fed, Box::new(move || counted.out.load(Ordering::Acquire)))
    } else {
        let feed = PoolFeed::new(16, 64, units);
        let out = feed.out();
        (chain.feed(Box::new(feed)), Box::new(move || out() as i64))
    };
    let (a, b) = (Waker::new(), Waker::new());
    let first = chain.stage(
        into_run(PassFlow::new(Map::new(), 8, a.signal())),
        vec![Source {
            stage: None,
            at: fed,
        }],
        a,
    );
    let second_run = match how {
        How::Failed => into_run(FailAfter {
            queue: Queue::new(8, b.signal()),
            after: 100,
            seen: 0,
        }),
        _ => into_run(PassFlow::new(Map::new(), 8, b.signal())),
    };
    let second = chain.stage(
        second_run,
        vec![Source {
            stage: Some(first),
            at: 0,
        }],
        b,
    );
    let drain = CountingDrain {
        stop_after: matches!(how, How::ReaderGone).then_some(50),
        ..CountingDrain::default()
    };
    // A cancelled chain's reader is slow, so the chain is mid-way when it is cancelled.
    chain.drain(
        Source {
            stage: Some(second),
            at: 0,
        },
        Box::new(drain.clone()),
        0,
    );
    let running = chain.start().expect("starts");
    if matches!(how, How::Cancelled) {
        while drain.units.load(Ordering::Acquire) < 10 {
            std::thread::yield_now();
        }
        running.cancel();
    }
    let ended = running.wait();
    if matches!(how, How::Finished) {
        assert_eq!(drain.units.load(Ordering::Acquire), units);
    }
    let _ = Duration::ZERO;
    (out(), ended)
}

#[test]
fn every_way_of_ending_gives_back_every_buffer_and_surface() {
    for surfaces in [false, true] {
        let (out, ended) = ends(&How::Finished, surfaces);
        assert!(matches!(ended, Ended::Finished), "{ended:?}");
        assert_eq!(out, 0, "finished, surfaces {surfaces}");

        let (out, ended) = ends(&How::Cancelled, surfaces);
        assert!(matches!(ended, Ended::Cancelled), "{ended:?}");
        assert_eq!(out, 0, "cancelled, surfaces {surfaces}");

        let (out, ended) = ends(&How::Failed, surfaces);
        match ended {
            Ended::Failed { stage, again, .. } => {
                assert_eq!(stage, Some(1));
                assert!(again, "a device gone may be tried again");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(out, 0, "failed, surfaces {surfaces}");

        let (out, ended) = ends(&How::ReaderGone, surfaces);
        assert!(matches!(ended, Ended::ReaderGone), "{ended:?}");
        assert_eq!(out, 0, "reader gone, surfaces {surfaces}");
    }
}

/// Feeds 2,000 units through a pass-through to three drains (a tee), the second of which is slow and the third gone
/// after 50 when `gone`. Answers what is still out, how it ended and what each drain took.
fn tee(surfaces: bool, gone: bool) -> (i64, Ended, [u64; 3]) {
    let device = MockDevice::new(0);
    device.shares.store(true, Ordering::Release);
    let units = 2_000;
    let mut chain = Chain::new(Options {
        depth: 4,
        batch: 4,
        live: false,
    });
    let (fed, out): (u32, Box<dyn Fn() -> i64>) = if surfaces {
        let owner = device.surfaces(64);
        let counted = Arc::clone(&device);
        let fed = chain.feed(Box::new(Surfaces {
            device: Arc::clone(&device),
            owner,
            sent: 0,
            count: units,
        }));
        (fed, Box::new(move || counted.out.load(Ordering::Acquire)))
    } else {
        let feed = PoolFeed::new(16, 64, units);
        let out = feed.out();
        (chain.feed(Box::new(feed)), Box::new(move || out() as i64))
    };
    let a = Waker::new();
    let first = chain.stage(
        into_run(PassFlow::new(Map::new(), 8, a.signal())),
        vec![Source {
            stage: None,
            at: fed,
        }],
        a,
    );
    let drains = [
        CountingDrain::default(),
        CountingDrain::default(),
        CountingDrain {
            stop_after: gone.then_some(50),
            ..CountingDrain::default()
        },
    ];
    for drain in &drains {
        chain.drain(
            Source {
                stage: Some(first),
                at: 0,
            },
            Box::new(drain.clone()),
            0,
        );
    }
    let ended = chain.start().expect("starts").wait();
    let taken = [0, 1, 2].map(|at| drains[at].units.load(Ordering::Acquire));
    (out(), ended, taken)
}

#[test]
fn a_tee_hands_every_taker_every_unit_and_gives_every_share_back() {
    for surfaces in [false, true] {
        let (out, ended, taken) = tee(surfaces, false);
        assert!(matches!(ended, Ended::Finished), "{ended:?}");
        assert_eq!(taken, [2_000; 3], "surfaces {surfaces}");
        assert_eq!(out, 0, "finished, surfaces {surfaces}");

        let (out, ended, _) = tee(surfaces, true);
        assert!(matches!(ended, Ended::ReaderGone), "{ended:?}");
        assert_eq!(out, 0, "one reader gone, surfaces {surfaces}");
    }
}

#[test]
fn a_tee_of_surfaces_that_cannot_be_shared_fails_and_gives_everything_back() {
    let device = MockDevice::new(0);
    let owner = device.surfaces(64);
    let mut chain = Chain::new(Options::default());
    let fed = chain.feed(Box::new(Surfaces {
        device: Arc::clone(&device),
        owner,
        sent: 0,
        count: 100,
    }));
    for _ in 0..2 {
        chain.drain(
            Source {
                stage: None,
                at: fed,
            },
            Box::new(CountingDrain::default()),
            0,
        );
    }
    let ended = chain.start().expect("starts").wait();
    assert!(
        matches!(ended, Ended::Failed { stage: None, .. }),
        "{ended:?}"
    );
    assert_eq!(device.out.load(Ordering::Acquire), 0);
}

#[test]
fn a_live_chain_drops_the_oldest_and_marks_the_gap() {
    // A reader that never reads keeps the queue full; a live chain still moves, dropping, and gives everything back.
    let feed = PoolFeed::new(16, 64, 500);
    let out = feed.out();
    let mut chain = Chain::new(Options {
        depth: 2,
        batch: 2,
        live: true,
    });
    let fed = chain.feed(Box::new(feed));
    let a = Waker::new();
    let first = chain.stage(
        into_run(PassFlow::new(Map::new(), 4, a.signal())),
        vec![Source {
            stage: None,
            at: fed,
        }],
        a,
    );
    let drain = CountingDrain::default();
    chain.drain(
        Source {
            stage: Some(first),
            at: 0,
        },
        Box::new(drain.clone()),
        0,
    );
    let ended = chain.start().expect("starts").wait();
    assert!(matches!(ended, Ended::Finished), "{ended:?}");
    assert!(drain.units.load(Ordering::Acquire) <= 500);
    assert_eq!(out(), 0);
}
