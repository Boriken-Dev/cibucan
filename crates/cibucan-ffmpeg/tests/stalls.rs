//! What does not answer does not hold the host: a candidate whose proof never answers is left out within its
//! deadline while the others are found, and a worker that stops giving anything is ended and its run fails in words.
//! The stand-in program plays the worker that does not answer.

#![cfg(feature = "library")]

extern crate alloc;

mod support;

use alloc::sync::Arc;
use core::time::Duration;
use std::path::PathBuf;
use std::time::Instant;

use cibucan::guatiao::library::ProviderError;
use cibucan::model::{Described, Limit, Open};
use cibucan::run::{Chain, Drain, Ended, Feed, Gone, Options, Waker};
use cibucan::testing::Folder;
use cibucan::unit::{Slots, Unit, unit_of_vec};
use cibucan::{BYTES, Source, into_run};
use cibucan_ffmpeg::steps::{DEVICES, FAILED, Library, WorkerFlow};

/// The stand-in in a directory of its own for `name`, with `config` beside it.
fn standin(name: &str, config: &str) -> (Folder, PathBuf) {
    let directory = Folder::new(&format!("stalls-{name}"));
    let program = directory.join(format!("worker{}", std::env::consts::EXE_SUFFIX));
    support::place(env!("CARGO_BIN_EXE_cibucan-ffmpeg-standin"), &program);
    std::fs::write(directory.join("standin.cfg"), config).expect("its configuration");
    (directory, program)
}

#[test]
fn a_candidate_that_never_answers_is_left_out_in_its_deadline_and_the_others_are_found() {
    cibucan::testing::within(120, || {
        // Every device's first proof, that it opens, never answers.
        let (_folder, worker) = standin("proofs", "silent=opens\n");
        let deadline = Duration::from_secs(1);
        let library = Library::proving(Some(worker), deadline);
        let began = Instant::now();
        let found = library.found().expect("found");
        let took = began.elapsed();
        for kind in DEVICES {
            assert!(
                found.failed.iter().any(
                    |failed| failed.starts_with(&format!("`{kind}`: it did not answer in 1 s"))
                ),
                "{kind}: {:?}",
                found.failed
            );
        }
        assert!(found.devices.is_empty());
        // The stand-in answered for the encoders, which did not have to open a device to be asked.
        assert!(
            found
                .encoders
                .iter()
                .any(|proven| !proven.hardware && !proven.picture),
            "{:?}",
            found.encoders
        );
        // Each silent proof cost its deadline and no more.
        let most = deadline * u32::try_from(DEVICES.len()).unwrap() + Duration::from_secs(60);
        assert!(took < most, "{took:?}");
    });
}

struct Bytes(Vec<Unit>);

impl Feed for Bytes {
    fn feed(&mut self, out: &mut Slots, _waker: &Waker) -> Result<bool, ProviderError> {
        while let Some(unit) = self.0.pop() {
            if let Err(unit) = out.put(unit) {
                self.0.push(unit);
                break;
            }
        }
        Ok(!self.0.is_empty())
    }
}

struct Nothing;

impl Drain for Nothing {
    fn take(&mut self, _output: u32, _unit: Unit) -> Result<(), Gone> {
        Ok(())
    }
}

#[test]
fn a_worker_that_stops_giving_anything_is_ended_and_its_run_fails_in_words() {
    cibucan::testing::within(120, || {
        let (_folder, worker) = standin("worker", "");
        let open = Open {
            edges: vec!["split".to_string(), "join.video/mp2t".to_string()],
            inputs: vec![Described::new(BYTES)],
            holds: vec![Vec::<Limit>::new()],
            ..Open::default()
        };
        let waker = Waker::new();
        let wake = {
            let waker = waker.clone();
            Arc::new(move || waker.wake())
        };
        let flow = WorkerFlow::start(&worker, &open, wake)
            .expect("started")
            .quiet_for(Duration::from_secs(2));
        let mut chain = Chain::new(Options::default());
        let units = (0..8).map(|_| unit_of_vec(vec![0x47; 188 * 100])).collect();
        let fed = chain.feed(Box::new(Bytes(units)));
        let stage = chain.stage(
            into_run(flow),
            vec![Source {
                stage: None,
                at: fed,
            }],
            waker,
        );
        chain.drain(
            Source {
                stage: Some(stage),
                at: 0,
            },
            Box::new(Nothing),
            0,
        );
        let began = Instant::now();
        let ended = chain.start().expect("started").wait();
        match ended {
            // Offered input it does not take, or given all of it and giving nothing: either way it stopped.
            Ended::Failed { error, .. } => assert!(
                error.message().contains("for 2 s") && error.message().contains("was ended"),
                "{}",
                error.message()
            ),
            other => panic!("{other:?}"),
        }
        assert!(began.elapsed() < Duration::from_secs(60));
    });
}

/// Every byte it is given, counted.
struct Counting(Arc<std::sync::Mutex<usize>>);

impl Drain for Counting {
    fn take(&mut self, _output: u32, unit: Unit) -> Result<(), Gone> {
        *self.0.lock().unwrap() += unit.bytes(0).map_or(0, <[u8]>::len);
        Ok(())
    }
}

#[test]
fn a_worker_that_wrote_all_it_had_and_never_exits_is_ended_and_its_run_finishes() {
    cibucan::testing::within(120, || {
        // It copies its input, says it finished, and never exits: a driver that hangs while the process ends.
        let (_folder, worker) = standin("hangs", "steps=finishes\n");
        let open = Open {
            edges: vec!["split".to_string(), "join.video/mp2t".to_string()],
            inputs: vec![Described::new(BYTES)],
            holds: vec![Vec::<Limit>::new()],
            ..Open::default()
        };
        let waker = Waker::new();
        let wake = {
            let waker = waker.clone();
            Arc::new(move || waker.wake())
        };
        let flow = WorkerFlow::start(&worker, &open, wake)
            .expect("started")
            .quiet_for(Duration::from_secs(2));
        let mut chain = Chain::new(Options::default());
        let units = (0..8).map(|_| unit_of_vec(vec![0x47; 188 * 100])).collect();
        let fed = chain.feed(Box::new(Bytes(units)));
        let stage = chain.stage(
            into_run(flow),
            vec![Source {
                stage: None,
                at: fed,
            }],
            waker,
        );
        let counted = Arc::new(std::sync::Mutex::new(0));
        chain.drain(
            Source {
                stage: Some(stage),
                at: 0,
            },
            Box::new(Counting(Arc::clone(&counted))),
            0,
        );
        let began = Instant::now();
        let ended = chain.start().expect("started").wait();
        assert!(matches!(ended, Ended::Finished), "{ended:?}");
        assert_eq!(*counted.lock().unwrap(), 8 * 188 * 100);
        assert!(began.elapsed() < Duration::from_secs(60));
    });
}

/// How a whole chain ends whose worker is the stand-in with `config`.
fn failure_of(name: &str, config: &str) -> ProviderError {
    let (_folder, worker) = standin(name, config);
    let open = Open {
        edges: vec!["split".to_string(), "join.video/mp2t".to_string()],
        inputs: vec![Described::new(BYTES)],
        holds: vec![Vec::<Limit>::new()],
        ..Open::default()
    };
    let waker = Waker::new();
    let wake = {
        let waker = waker.clone();
        Arc::new(move || waker.wake())
    };
    let flow = WorkerFlow::start(&worker, &open, wake).expect("started");
    let mut chain = Chain::new(Options::default());
    let units = (0..8).map(|_| unit_of_vec(vec![0x47; 188 * 100])).collect();
    let fed = chain.feed(Box::new(Bytes(units)));
    let stage = chain.stage(
        into_run(flow),
        vec![Source {
            stage: None,
            at: fed,
        }],
        waker,
    );
    chain.drain(
        Source {
            stage: Some(stage),
            at: 0,
        },
        Box::new(Nothing),
        0,
    );
    match chain.start().expect("started").wait() {
        Ended::Failed { error, .. } => error,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_worker_that_failed_is_no_mistake_of_the_host_and_a_refusal_keeps_its_status() {
    cibucan::testing::within(120, || {
        let internal = cibucan::error::internal("").status;
        let killed = failure_of("killed", "steps=ends\n");
        assert_eq!(killed.status, internal, "{}", killed.message());
        let crashed = failure_of("crashed", "steps=ends\nsays=the driver fell over\n");
        assert_eq!(crashed.status, internal);
        assert_eq!(crashed.message(), "the worker failed: the driver fell over");
        let refusal = cibucan::error::bad_value("");
        let refused = failure_of(
            "refused",
            &format!(
                "steps=ends\nsays={FAILED} {}: no picture: in it\n",
                u32::from(refusal.status)
            ),
        );
        assert_eq!(refused.status, refusal.status);
        assert_eq!(refused.message(), "no picture: in it");
    });
}
