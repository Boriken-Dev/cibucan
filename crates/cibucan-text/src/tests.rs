use alloc::sync::Arc;
use core::sync::atomic::Ordering;
use std::sync::Mutex;

use cibucan::model::Described;
use cibucan::plan::{Request, Source, Want, plan};
use cibucan::run::{Chain, Ended, Feed, Options, Waker};
use cibucan::testing::CountingDrain;
use cibucan::unit::{Slots, unit_of_vec};

use super::*;

/// A feed of a few units of text, cut anywhere.
struct Text(Vec<&'static [u8]>);

impl Feed for Text {
    fn feed(&mut self, out: &mut Slots, _waker: &Waker) -> Result<bool, ProviderError> {
        while !out.is_full() && !self.0.is_empty() {
            let piece = self.0.remove(0);
            let _ = out.put(unit_of_vec(piece.to_vec()));
        }
        Ok(!self.0.is_empty())
    }
}

fn text_flow() -> Described {
    Described::new(BYTES).with(cibucan::model::bytes::TYPE, "text/csv")
}

#[test]
fn lines_split_by_key_come_out_as_flows_nobody_knew_beforehand() {
    cibucan::testing::within(120, || {
        let step = TextStep::from(TextConfig {
            room: 2,
            ..TextConfig::default()
        });
        let found = plan(&Request {
            have: vec![text_flow()],
            want: vec![Want::of(LINES)],
            steps: vec![step.edges().expect("edges")],
            ..Request::default()
        })
        .expect("a way");
        assert_eq!(found.stages.len(), 1);
        let open = |edge: &str, input: Described, waker: &Waker| {
            step.open(
                Open {
                    edges: vec![edge.to_string()],
                    inputs: vec![input],
                    ..Open::default()
                },
                waker.signal(),
            )
            .expect("opens")
        };
        let mut chain = Chain::new(Options {
            depth: 2,
            batch: 2,
            live: false,
        });
        let feed = chain.feed(Box::new(Text(vec![
            b"a,1\nb,2\nc",
            b",3\na,4\n",
            b"d,5\nb,6\na,7",
        ])));
        let (lines_waker, split_waker) = (Waker::new(), Waker::new());
        let lines = chain.stage(
            open("lines", text_flow(), &lines_waker),
            vec![Source {
                stage: None,
                at: feed,
            }],
            lines_waker,
        );
        let split = chain.stage(
            open("split", Described::new(LINES), &split_waker),
            vec![Source {
                stage: Some(lines),
                at: 0,
            }],
            split_waker,
        );
        let drain = CountingDrain {
            outputs: Arc::new(Mutex::new(Vec::with_capacity(64))),
            ..CountingDrain::default()
        };
        chain.drain_rest(split, Box::new(drain.clone()));
        let ended = chain.start().expect("starts").wait();
        assert!(matches!(ended, Ended::Finished), "{ended:?}");
        assert_eq!(drain.units.load(Ordering::Acquire), 7);
        let outputs = drain.outputs.lock().expect("kept").clone();
        // a, b, c, d: four flows, numbered as their keys first came.
        let count = |output: u32| outputs.iter().filter(|at| **at == output).count();
        assert_eq!([count(0), count(1), count(2), count(3)], [3, 2, 1, 1]);
    });
}

#[test]
fn a_line_longer_than_held_fails_the_run() {
    cibucan::testing::within(120, || {
        let step = TextStep::from(TextConfig {
            max_line: 4,
            ..TextConfig::default()
        });
        let mut run = cibucan::RunHandle::new(
            step.open(
                Open {
                    edges: vec!["lines".to_string()],
                    inputs: vec![text_flow()],
                    ..Open::default()
                },
                cibucan::flow::no_signal(),
            )
            .expect("opens"),
        );
        let mut slots = Slots::new(1);
        slots
            .put(unit_of_vec(b"far too long\n".to_vec()))
            .expect("room");
        let refused = run.offer(0, &mut slots).expect_err("too long");
        assert!(refused.message().contains("longer"), "{refused:?}");
    });
}

#[test]
fn it_passes_the_contract_suite() {
    cibucan::testing::within(120, || {
        let step = TextStep::default();
        let open = Open {
            edges: vec!["lines".to_string()],
            inputs: vec![text_flow()],
            ..Open::default()
        };
        cibucan::testing::suite(&step, &open, &|| vec![unit_of_vec(b"x\ny\n".to_vec())])
            .expect("passes");
    });
}
