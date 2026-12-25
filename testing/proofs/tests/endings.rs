//! However a chain ends (finished, cancelled, failed in the middle, its reader gone), every buffer and every surface
//! is given back: counted.

extern crate alloc;

use alloc::sync::Arc;
use core::sync::atomic::Ordering;

use cibucan::guatiao::Map;
use cibucan::guatiao::library::ProviderError;
use cibucan::run::{Chain, Ended, Feed, Options, Waker};
use cibucan::testing::{CountingDrain, MockDevice, PassFlow, PoolFeed, Queue};
use cibucan::unit::{Batch, Slots};
use cibucan::{Flow, Source, into_run};

/// A pass-through that fails after `after` units, or at its end if fewer came.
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
        // A live chain may drop so many that fewer than `after` came: it fails all the same.
        Err(cibucan::error::gone("the device went away"))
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

/// A feed that stops after `left` units and gives nothing more until its chain is cancelled: a chain that cannot
/// finish before it is, whatever a live chain drops.
struct Stalls {
    feed: Box<dyn Feed>,
    left: usize,
}

impl Feed for Stalls {
    fn feed(&mut self, out: &mut Slots, waker: &Waker) -> Result<bool, ProviderError> {
        if self.left == 0 {
            return Ok(true);
        }
        let before = out.filled();
        let more = self.feed.feed(out, waker)?;
        self.left = self.left.saturating_sub(out.filled() - before);
        Ok(more)
    }
}

enum How {
    Finished,
    Cancelled,
    Failed,
    ReaderGone,
}

/// Runs a chain of `stages` pass-throughs (the second fails when `how` says so) that ends `how`, from memory or from
/// surfaces, under `options`; with `alone`, its flow says its units stand alone, so a live chain may drop them.
/// Answers what is still out and how it ended.
fn ends(how: &How, surfaces: bool, options: Options, stages: usize, alone: bool) -> (i64, Ended) {
    let device = MockDevice::new(0);
    let units = 2_000;
    let mut chain = Chain::new(options);
    let description = if alone {
        let mut map = Map::new();
        map.set(cibucan::model::property::ALONE, true);
        map
    } else {
        Map::new()
    };
    let (fed, out): (u32, Box<dyn Fn() -> i64>) = if surfaces {
        let owner = device.surfaces(64);
        let counted = Arc::clone(&device);
        let feed = Box::new(Surfaces {
            device: Arc::clone(&device),
            owner,
            sent: 0,
            count: units,
        });
        let fed = chain.described_feed(
            stalls(how, options.live && alone, feed),
            description.clone(),
        );
        (fed, Box::new(move || counted.out.load(Ordering::Acquire)))
    } else {
        let feed = PoolFeed::new(16, 64, units);
        let out = feed.out();
        (
            chain.described_feed(
                stalls(how, options.live && alone, Box::new(feed)),
                description.clone(),
            ),
            Box::new(move || out() as i64),
        )
    };
    let mut source = Source {
        stage: None,
        at: fed,
    };
    for at in 0..stages {
        let waker = Waker::new();
        let run = if at == 1 && matches!(how, How::Failed) {
            into_run(FailAfter {
                queue: Queue::new(8, waker.signal()),
                after: 100,
                seen: 0,
            })
        } else {
            into_run(PassFlow::new(description.clone(), 8, waker.signal()))
        };
        let stage = chain.stage(run, vec![source], waker);
        source = Source {
            stage: Some(stage),
            at: 0,
        };
    }
    let drain = CountingDrain {
        // A live chain of units that stand alone may hand the drain a single one: it gives up at the first.
        stop_after: matches!(how, How::ReaderGone).then_some(if options.live && alone {
            0
        } else {
            50
        }),
        ..CountingDrain::default()
    };
    chain.drain(source, Box::new(drain.clone()), 0);
    let running = chain.start().expect("starts");
    let drops = running.drops();
    if matches!(how, How::Cancelled) {
        let deadline = std::time::Instant::now() + core::time::Duration::from_secs(60);
        while drain.units.load(Ordering::Acquire) < 1 {
            assert!(
                std::time::Instant::now() < deadline,
                "nothing reached the drain"
            );
            std::thread::yield_now();
        }
        running.cancel();
    }
    let ended = running.wait();
    if matches!(how, How::Finished) {
        assert_eq!(
            drain.units.load(Ordering::Acquire) + drops.total(),
            units,
            "every unit is taken, or dropped once"
        );
        if !(options.live && alone) {
            assert_eq!(
                drops.total(),
                0,
                "only a live flow of units that stand alone drops"
            );
        }
    }
    (out(), ended)
}

/// Cancelled, or its reader gone when a live chain may drop nearly everything: the feed stalls, so the chain cannot
/// finish first.
fn stalls(how: &How, drops: bool, feed: Box<dyn Feed>) -> Box<dyn Feed> {
    if matches!(how, How::Cancelled) || (drops && matches!(how, How::ReaderGone)) {
        Box::new(Stalls { feed, left: 50 })
    } else {
        feed
    }
}

#[test]
fn every_way_of_ending_gives_back_every_buffer_and_surface() {
    cibucan::testing::within(120, || {
        let shapes = [
            (
                Options {
                    depth: 4,
                    batch: 4,
                    live: false,
                },
                2,
                false,
            ),
            (
                Options {
                    depth: 1,
                    batch: 1,
                    live: false,
                },
                3,
                false,
            ),
            (
                Options {
                    depth: 1,
                    batch: 1,
                    live: true,
                },
                3,
                false,
            ),
            (
                Options {
                    depth: 1,
                    batch: 1,
                    live: true,
                },
                3,
                true,
            ),
            (
                Options {
                    depth: 2,
                    batch: 3,
                    live: true,
                },
                3,
                true,
            ),
        ];
        for (options, stages, alone) in shapes {
            for surfaces in [false, true] {
                let what =
                    format!("{options:?}, {stages} stages, alone {alone}, surfaces {surfaces}");
                let (out, ended) = ends(&How::Finished, surfaces, options, stages, alone);
                assert!(matches!(ended, Ended::Finished), "{ended:?}");
                assert_eq!(out, 0, "finished, {what}");

                let (out, ended) = ends(&How::Cancelled, surfaces, options, stages, alone);
                assert!(matches!(ended, Ended::Cancelled), "{ended:?}");
                assert_eq!(out, 0, "cancelled, {what}");

                let (out, ended) = ends(&How::Failed, surfaces, options, stages, alone);
                match ended {
                    Ended::Failed { stage, again, .. } => {
                        assert_eq!(stage, Some(1));
                        assert!(again, "a device gone may be tried again");
                    }
                    other => panic!("{other:?}"),
                }
                assert_eq!(out, 0, "failed, {what}");

                let (out, ended) = ends(&How::ReaderGone, surfaces, options, stages, alone);
                assert!(matches!(ended, Ended::ReaderGone), "{ended:?}");
                assert_eq!(out, 0, "reader gone, {what}");
            }
        }
    });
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
    cibucan::testing::within(120, || {
        for surfaces in [false, true] {
            let (out, ended, taken) = tee(surfaces, false);
            assert!(matches!(ended, Ended::Finished), "{ended:?}");
            assert_eq!(taken, [2_000; 3], "surfaces {surfaces}");
            assert_eq!(out, 0, "finished, surfaces {surfaces}");

            let (out, ended, _) = tee(surfaces, true);
            assert!(matches!(ended, Ended::ReaderGone), "{ended:?}");
            assert_eq!(out, 0, "one reader gone, surfaces {surfaces}");
        }
    });
}

#[test]
fn a_tee_of_surfaces_that_cannot_be_shared_fails_and_gives_everything_back() {
    cibucan::testing::within(120, || {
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
    });
}

#[test]
fn a_live_chain_drops_the_oldest_and_marks_the_gap() {
    cibucan::testing::within(120, || {
        // A reader that never reads keeps the queue full; a live chain still moves, dropping, and gives everything back.
        let feed = PoolFeed::new(16, 64, 500);
        let out = feed.out();
        let mut chain = Chain::new(Options {
            depth: 2,
            batch: 2,
            live: true,
        });
        let mut alone = Map::new();
        alone.set(cibucan::model::property::ALONE, true);
        let fed = chain.described_feed(Box::new(feed), alone.clone());
        let a = Waker::new();
        let first = chain.stage(
            into_run(PassFlow::new(alone, 4, a.signal())),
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
    });
}
