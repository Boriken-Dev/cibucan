//! A form the core has never heard of, known only to two separate plugin libraries, chained by the planner and run.

extern crate alloc;

use alloc::sync::Arc;
use std::sync::Mutex;

use cibucan::model::{Described, Limit};
use cibucan::plan::{Request, Want, plan};
use cibucan::run::{Chain, Drain, Ended, Feed, Gone, Options, Waker};
use cibucan::unit::{Slots, Unit, unit_of_vec};
use cibucan::{BYTES, Step};
use cibucan_proofs::{load, step};
use guatiao::library::ProviderError;

struct Words(Vec<&'static [u8]>);

impl Feed for Words {
    fn feed(&mut self, out: &mut Slots, _waker: &Waker) -> Result<bool, ProviderError> {
        while !out.is_full() && !self.0.is_empty() {
            let _ = out.put(unit_of_vec(self.0.remove(0).to_vec()));
        }
        Ok(!self.0.is_empty())
    }
}

#[derive(Clone, Default)]
struct Kept(Arc<Mutex<Vec<u8>>>);

impl Drain for Kept {
    fn take(&mut self, _output: u32, unit: Unit) -> Result<(), Gone> {
        self.0
            .lock()
            .expect("kept")
            .extend_from_slice(unit.bytes(0).unwrap_or(&[]));
        Ok(())
    }
}

#[test]
fn a_form_only_two_plugins_know_is_planned_through_and_run() {
    cibucan::testing::within(120, || {
        let registry = load(&["cibucan_test_flonk_maker", "cibucan_test_flonk_reader"]);
        let steps: Vec<Arc<dyn Step>> = vec![
            step(&registry, "test_flonk_reader"),
            step(&registry, "test_flonk_maker"),
        ];
        let have = vec![Described::new(BYTES).with(cibucan::model::bytes::TYPE, "plain")];
        let request = Request {
            have: have.clone(),
            want: vec![
                Want::of(BYTES).holding(Limit::exactly(cibucan::model::bytes::TYPE, "unflonked")),
            ],
            steps: steps
                .iter()
                .map(|step| step.edges().expect("edges"))
                .collect(),
            ..Request::default()
        };
        let found = plan(&request).expect("a way through the invented form");
        assert_eq!(found.stages.len(), 2);
        assert_eq!(found.stages[0].edges, vec!["make".to_string()]);
        assert_eq!(found.stages[0].gives[0].form, "flonk.wibble");
        assert_eq!(found.stages[1].edges, vec!["read".to_string()]);

        let borrowed: Vec<&dyn Step> = steps.iter().map(|step| &**step).collect();
        let mut chain = Chain::of_plan(
            &found,
            &have,
            &borrowed,
            vec![Box::new(Words(vec![b"hello ", b"flonk ", b"wibble"]))],
            Options::default(),
        )
        .expect("opens");
        let kept = Kept::default();
        chain.drain(found.outputs[0], Box::new(kept.clone()), 0);
        let ended = chain.start().expect("starts").wait();
        assert!(matches!(ended, Ended::Finished), "{ended:?}");
        assert_eq!(&*kept.0.lock().expect("kept"), b"hello flonk wibble");
        drop(borrowed);
        drop(steps);
        drop(registry);
    });
}

#[test]
fn without_the_reader_there_is_no_way_and_the_planner_says_why() {
    cibucan::testing::within(120, || {
        let registry = load(&["cibucan_test_flonk_maker"]);
        let maker = step(&registry, "test_flonk_maker");
        let refused = plan(&Request {
            have: vec![Described::new(BYTES).with(cibucan::model::bytes::TYPE, "plain")],
            want: vec![
                Want::of(BYTES).holding(Limit::exactly(cibucan::model::bytes::TYPE, "unflonked")),
            ],
            steps: vec![maker.edges().expect("edges")],
            ..Request::default()
        })
        .expect_err("no reader");
        assert!(
            refused
                .reasons
                .iter()
                .any(|reason| reason.contains("never holding `type`")),
            "{refused}"
        );
    });
}
