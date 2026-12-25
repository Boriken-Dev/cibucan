//! A mock device: surfaces ready late, a reader that asks before they are, steps joined and not joined, and what
//! leaving the device costs.

extern crate alloc;

use alloc::sync::Arc;
use core::sync::atomic::Ordering;

use cibucan::guatiao::Map;
use cibucan::guatiao::library::{Object, ProviderError};
use cibucan::model::{Cost, Described, Edge, Edges, Input, Open, Output};
use cibucan::plan::{Request, Want, plan};
use cibucan::run::{Chain, Ended, Options, Waker};
use cibucan::testing::{CountingDrain, MOCK_SURFACE, MockDevice, MockSurfaces, PoolFeed, Queue};
use cibucan::unit::Batch;
use cibucan::{Flow, Run, Signal, Step, Target, into_run, readiness};

/// A device step: `upload` turns units of memory into surfaces, `download` waits for a surface to be ready and
/// gives a unit of memory. Joined, both run in one stage and the surface never leaves.
struct Device {
    device: Arc<MockDevice>,
    owner: Arc<MockSurfaces>,
    joins: Option<String>,
}

fn on(output: Output) -> Output {
    Output {
        on: Some(MOCK_SURFACE.to_string()),
        ..output
    }
}

fn edge(name: &str, takes: Input, gives: Output, joins: Option<String>) -> Edge {
    Edge {
        name: name.to_string(),
        takes: vec![takes],
        gives: vec![gives],
        cost: Cost {
            per_unit: 1.0,
            ..Cost::default()
        },
        joins,
        ..Edge::default()
    }
}

impl Step for Device {
    fn edges(&self) -> Result<Edges, ProviderError> {
        Ok(Edges {
            step: "mock device".to_string(),
            edges: vec![
                edge(
                    "upload",
                    Input::of("raw"),
                    on(Output::of("frame")),
                    self.joins.clone(),
                ),
                edge(
                    "download",
                    Input {
                        on: vec![MOCK_SURFACE.to_string()],
                        ..Input::of("frame")
                    },
                    Output::of("frame"),
                    self.joins.clone(),
                ),
            ],
            why: None,
        })
    }

    fn open(
        &self,
        open: Open,
        signal: Object<dyn Signal>,
    ) -> Result<Object<dyn Run>, ProviderError> {
        Ok(into_run(DeviceFlow {
            upload: open.edges.first().is_some_and(|name| name == "upload"),
            download: open.edges.last().is_some_and(|name| name == "download"),
            device: Arc::clone(&self.device),
            owner: Arc::clone(&self.owner),
            queue: Queue::new(8, signal),
            made: 0,
        }))
    }
}

struct DeviceFlow {
    upload: bool,
    download: bool,
    device: Arc<MockDevice>,
    owner: Arc<MockSurfaces>,
    queue: Queue,
    made: u64,
}

impl Flow for DeviceFlow {
    fn poll(&mut self) -> u32 {
        self.queue.poll()
    }

    fn offer(&mut self, _input: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError> {
        let (device, owner, upload) = (&self.device, &self.owner, self.upload);
        let made = &mut self.made;
        Ok(self.queue.offer(units, |unit| {
            if !upload {
                return unit;
            }
            // The memory goes back now; the picture is the device's.
            *made += 1;
            device.surface(owner, *made % 64)
        }))
    }

    fn pull(&mut self, _output: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError> {
        if !self.download {
            return Ok(self.queue.pull(units));
        }
        // Asks the surface whether it is ready until it is, never sleeping: the mock's surfaces are ready a few asks
        // late, and every early ask is counted by the device.
        let mut staged = cibucan::unit::Slots::new(1);
        let mut batch = Batch::of(&mut staged);
        let answer = self.queue.pull(&mut batch);
        let Some(surface) = staged.take() else {
            return Ok(answer & !0xFFFF_FFFF);
        };
        loop {
            match surface.ready() {
                1 => break,
                0 => core::hint::spin_loop(),
                _ => return Err(cibucan::error::gone("the surface will never be ready")),
            }
        }
        let mut copy = cibucan::unit::unit_of_vec(vec![0u8; 8]);
        copy.set_place(surface.start(), surface.length());
        drop(surface);
        let _ = units.put(copy);
        Ok(1 | (answer & !0xFFFF_FFFF))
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

/// A step on the processor: `raw` to `frame` in memory.
struct Processor(f32);

impl Step for Processor {
    fn edges(&self) -> Result<Edges, ProviderError> {
        let mut convert = edge("convert", Input::of("raw"), Output::of("frame"), None);
        convert.cost.per_unit = self.0;
        Ok(Edges {
            step: "processor".to_string(),
            edges: vec![convert],
            why: None,
        })
    }

    fn open(
        &self,
        _open: Open,
        signal: Object<dyn Signal>,
    ) -> Result<Object<dyn Run>, ProviderError> {
        Ok(into_run(cibucan::testing::PassFlow::new(
            Map::new(),
            8,
            signal,
        )))
    }
}

fn request(device: &Device, processor: f32, leaving: f32) -> Request {
    Request {
        have: vec![Described::new("raw")],
        want: vec![Want::of("frame")],
        steps: vec![
            device.edges().expect("edges"),
            Processor(processor).edges().expect("edges"),
        ],
        leaving,
        ..Request::default()
    }
}

#[test]
fn joined_steps_keep_surfaces_on_the_device_and_leaving_it_costs() {
    cibucan::testing::within(120, || {
        let device = MockDevice::new(3);
        let joined = Device {
            owner: device.surfaces(64),
            device: Arc::clone(&device),
            joins: Some("mock".to_string()),
        };
        // Joined: one stage, nothing leaves the device between upload and download, 2 against the processor's 2.5.
        let found = plan(&request(&joined, 2.5, 1.0)).expect("a way");
        assert_eq!(found.stages.len(), 1);
        assert!(found.stages[0].joined);
        assert_eq!(
            found.stages[0].edges,
            vec!["upload".to_string(), "download".to_string()]
        );

        let apart = Device {
            owner: device.surfaces(64),
            device: Arc::clone(&device),
            joins: None,
        };
        // Not joined, the surface leaves the step for another stage, which costs 1: 3 against 2.5, the processor wins.
        let found = plan(&request(&apart, 2.5, 1.0)).expect("a way");
        assert_eq!(found.stages.len(), 1);
        assert_eq!(found.stages[0].edges, vec!["convert".to_string()]);
        // Cheaper to leave than to convert on the processor: two stages, not joined.
        let found = plan(&request(&apart, 5.0, 1.0)).expect("a way");
        assert_eq!(found.stages.len(), 2);
        assert!(!found.stages.iter().any(|stage| stage.joined));
    });
}

fn run(device_step: &Device, device: &Arc<MockDevice>, units: u64) -> Ended {
    let asked = request(device_step, 100.0, 0.5);
    let found = plan(&asked).expect("a way");
    let feed = PoolFeed::new(8, 16, units);
    let out = feed.out();
    let steps: Vec<&dyn Step> = vec![device_step, &Processor(100.0)];
    let mut chain = Chain::of_plan(
        &found,
        &asked.have,
        &steps,
        vec![Box::new(feed)],
        Options::default(),
    )
    .expect("opens");
    let drain = CountingDrain::default();
    chain.drain(found.outputs[0], Box::new(drain.clone()), 0);
    let ended = chain.start().expect("starts").wait();
    assert_eq!(drain.units.load(Ordering::Acquire), units);
    assert_eq!(out(), 0, "every buffer is back");
    assert_eq!(
        device.out.load(Ordering::Acquire),
        0,
        "every surface is back"
    );
    ended
}

#[test]
fn surfaces_ready_late_are_waited_for_by_asking_never_by_sleeping() {
    cibucan::testing::within(120, || {
        let device = MockDevice::new(3);
        for joins in [Some("mock".to_string()), None] {
            let step = Device {
                owner: device.surfaces(64),
                device: Arc::clone(&device),
                joins,
            };
            let ended = run(&step, &device, 200);
            assert!(matches!(ended, Ended::Finished), "{ended:?}");
        }
        assert_eq!(device.made.load(Ordering::Acquire), 400);
        assert!(
            device.early.load(Ordering::Acquire) >= 400 * 3,
            "every surface was asked before it was ready"
        );
        let _ = readiness::OUTPUT;
        let _ = Waker::new();
    });
}

/// A window of the application's: it knows when the last holder let it go.
struct Window(Arc<core::sync::atomic::AtomicBool>);

impl Target for Window {
    fn kind(&self) -> String {
        "mock.window".to_string()
    }

    fn handle(&self) -> u64 {
        7
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// A step whose units are shown on the target its run was opened with, held for the run.
struct Shows;

struct ShowsFlow {
    queue: Queue,
    _target: Object<dyn Target>,
}

impl Flow for ShowsFlow {
    fn poll(&mut self) -> u32 {
        self.queue.poll()
    }

    fn offer(&mut self, _input: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError> {
        Ok(self.queue.offer(units, |unit| unit))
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

impl Step for Shows {
    fn edges(&self) -> Result<Edges, ProviderError> {
        Ok(Edges {
            step: "shows".to_string(),
            edges: vec![edge(
                "show",
                Input::of("frame"),
                on(Output::of("frame")),
                None,
            )],
            why: None,
        })
    }

    fn open(
        &self,
        _open: Open,
        _signal: Object<dyn Signal>,
    ) -> Result<Object<dyn Run>, ProviderError> {
        Err(cibucan::error::unsupported("this step shows on a target"))
    }

    fn open_to(
        &self,
        _open: Open,
        signal: Object<dyn Signal>,
        target: Object<dyn Target>,
    ) -> Result<Object<dyn Run>, ProviderError> {
        if target.kind() != "mock.window" {
            return Err(cibucan::error::unsupported("not a window of the mock's"));
        }
        Ok(into_run(ShowsFlow {
            queue: Queue::new(8, signal),
            _target: target,
        }))
    }
}

#[test]
fn a_surface_shown_or_given_back_from_any_thread_goes_back_once_and_a_run_holds_its_target() {
    cibucan::testing::within(120, || {
        let device = MockDevice::new(0);
        device.shows.store(true, Ordering::Release);
        let owner = device.surfaces(16);
        let counted = Arc::new(core::sync::atomic::AtomicI64::new(0));
        let mut threads = Vec::new();
        for at in 0..16u64 {
            let surface = device.surface(&owner, at);
            // Half go through a receiver that does not know the surface's kind: it wraps and hands them on.
            let surface = if at % 2 == 0 {
                cibucan::unit::counted(surface, &counted)
            } else {
                surface
            };
            threads.push(std::thread::spawn(move || {
                if at < 8 {
                    assert!(surface.present().is_ok(), "shown");
                } else {
                    drop(surface);
                }
            }));
        }
        for thread in threads {
            thread.join().expect("a thread of its own");
        }
        assert_eq!(device.out.load(Ordering::Acquire), 0);
        assert_eq!(device.shown.load(Ordering::Acquire), 8);
        assert_eq!(counted.load(Ordering::Acquire), 0);

        // A device that shows nothing hands the unit back, to be given back as any other.
        device.shows.store(false, Ordering::Release);
        let surface = device.surface(&owner, 0);
        let back = surface.present().expect_err("handed back");
        std::thread::spawn(move || drop(back))
            .join()
            .expect("given back");
        assert_eq!(device.out.load(Ordering::Acquire), 0);
        assert_eq!(device.shown.load(Ordering::Acquire), 8);

        // The target is held for the run, and let go with it; a step that shows nothing refuses one.
        let gone = Arc::new(core::sync::atomic::AtomicBool::new(false));
        let open = Open {
            edges: vec!["show".to_string()],
            inputs: vec![Described::new("frame")],
            ..Open::default()
        };
        let run = Shows
            .open_to(
                open.clone(),
                cibucan::flow::no_signal(),
                Window(Arc::clone(&gone)).into_object(),
            )
            .expect("opens on a window");
        assert!(!gone.load(Ordering::Acquire), "held while the run is");
        drop(run);
        assert!(gone.load(Ordering::Acquire), "let go with the run");
        let refused = cibucan::testing::PassStep::new("frame")
            .open_to(
                open,
                cibucan::flow::no_signal(),
                Window(Arc::default()).into_object(),
            )
            .expect_err("refused");
        assert!(cibucan::error::is_unsupported(&refused));
    });
}
