//! A plugin that makes `flonk.wibble`, a form nothing else here has heard of, from bytes the description calls
//! `plain`: each byte one more. Only the reader beside it knows the form.

use cibucan::guatiao::Provider;
use cibucan::guatiao::library::{Object, ProviderError};
use cibucan::model::{Edge, Edges, Input, Limit, Open, Output};
use cibucan::testing::Queue;
use cibucan::unit::{Batch, Pool};
use cibucan::{BYTES, Flow, Run, Signal, Step, into_run};

/// The invented form.
const FLONK: &str = "flonk.wibble";

/// The maker.
#[derive(Debug, Default, Provider)]
#[provider(Step, crate = ::cibucan::guatiao, id = "test_flonk_maker", name = "Flonk maker")]
pub struct FlonkMaker;

impl Step for FlonkMaker {
    fn edges(&self) -> Result<Edges, ProviderError> {
        Ok(Edges {
            step: "flonk maker".to_string(),
            edges: vec![Edge {
                name: "make".to_string(),
                takes: vec![
                    Input::of(BYTES)
                        .accepting(Limit::one_of(cibucan::model::bytes::TYPE, ["plain"])),
                ],
                gives: vec![Output::of(FLONK).setting("wobble", 3u64)],
                streams: true,
                ..Edge::default()
            }],
            why: None,
        })
    }

    fn open(
        &self,
        _open: Open,
        signal: Object<dyn Signal>,
    ) -> Result<Object<dyn Run>, ProviderError> {
        Ok(into_run(Make {
            queue: Queue::new(8, signal),
            pool: Pool::new(12, 256),
        }))
    }
}

/// Each unit copied into the maker's own pool, a byte one more.
#[derive(Debug)]
struct Make {
    queue: Queue,
    pool: Pool,
}

impl Flow for Make {
    fn poll(&mut self) -> u32 {
        self.queue.poll()
    }

    fn offer(&mut self, _input: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError> {
        let pool = &self.pool;
        let mut failed = false;
        let answer = self.queue.offer(units, |unit| {
            let Some(mut made) = pool.take() else {
                failed = true;
                return unit;
            };
            let bytes = unit.bytes(0).unwrap_or(&[]);
            let len = bytes
                .len()
                .min(made.bytes_mut(0).map_or(0, |room| room.len()));
            if let Some(room) = made.bytes_mut(0) {
                for (to, from) in room.iter_mut().zip(&bytes[..len]) {
                    *to = from.wrapping_add(1);
                }
            }
            made.set_len(0, len as u64);
            made.set_place(unit.start(), unit.length());
            made.set_flags(unit.flags());
            made
        });
        if failed {
            return Err(cibucan::error::busy("every buffer of the maker is out"));
        }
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

    fn describe(&mut self, _output: u32) -> Result<cibucan::guatiao::Map, ProviderError> {
        let mut description = cibucan::guatiao::Map::new();
        description.set("wobble", 3u64);
        Ok(description)
    }

    fn cancel(&mut self) {
        self.queue.clear();
    }
}

cibucan::guatiao::providers!(FlonkMaker);
