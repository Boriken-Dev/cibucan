//! A plugin of one pass-through step, for the tests and the benchmarks that cross a plugin boundary.

use cibucan::guatiao::Provider;
use cibucan::guatiao::library::{Object, ProviderError};
use cibucan::model::{Edges, Open};
use cibucan::testing::PassStep;
use cibucan::{Run, Signal, Step};

/// The form it passes.
const FORM: &str = "bench.unit";

/// Passes `bench.unit` through.
#[derive(Debug, Provider)]
#[provider(Step, crate = ::cibucan::guatiao, id = "test_pass", name = "Pass")]
pub struct Pass(PassStep);

impl Default for Pass {
    fn default() -> Pass {
        Pass(PassStep::new(FORM))
    }
}

impl Step for Pass {
    fn edges(&self) -> Result<Edges, ProviderError> {
        self.0.edges()
    }

    fn open(
        &self,
        open: Open,
        signal: Object<dyn Signal>,
    ) -> Result<Object<dyn Run>, ProviderError> {
        self.0.open(open, signal)
    }
}

cibucan::guatiao::providers!(Pass);
