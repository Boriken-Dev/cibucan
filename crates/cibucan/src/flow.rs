//! Both sides of a run in plain Rust: [`Flow`], what a step implements, and [`RunHandle`], what a caller drives.
//!
//! A step written in Rust implements [`Flow`] over typed [`Batch`]es and hands it out with [`into_run`]; the bytes
//! of the `cibucan_run` slots are read as units here, once, so an implementation never sees them. A caller wraps the
//! `Object<dyn Run>` a step opened in a [`RunHandle`] and moves its own [`Slots`].

#![forbid(unsafe_code)]

use alloc::sync::Arc;

use guatiao::Map;
use guatiao::library::{Object, ProviderError};

use crate::kinds::{Run, Signal, moved};
use crate::model::Progress;
use crate::unit::{Batch, Slots};

/// A run, as a step writes it in Rust. Every method answers at once; `signal`, given at open, is what it calls when
/// it can move again.
pub trait Flow: Send + 'static {
    /// What holds now: [`readiness`](crate::kinds::readiness).
    fn poll(&mut self) -> u32;

    /// Takes units from the front of `units` for input `input`, emptying each slot it takes; answers how many and
    /// [`moved`] bits.
    ///
    /// # Errors
    ///
    /// The run failed; [`error`](crate::error) says whether trying again could help.
    fn offer(&mut self, input: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError>;

    /// Fills `units` from output `output`; answers how many and [`moved`] bits.
    ///
    /// # Errors
    ///
    /// As [`offer`](Flow::offer).
    fn pull(&mut self, output: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError>;

    /// No more input on `input`.
    ///
    /// # Errors
    ///
    /// As [`offer`](Flow::offer).
    fn end(&mut self, input: u32) -> Result<(), ProviderError>;

    /// How many outputs there are now.
    fn outputs(&mut self) -> u32;

    /// Output `output`'s description now.
    ///
    /// # Errors
    ///
    /// Not found for an output it does not have.
    fn describe(&mut self, output: u32) -> Result<Map, ProviderError>;

    /// How far it is.
    fn progress(&mut self) -> Progress {
        Progress::default()
    }

    /// Ends it now, giving back what it holds.
    fn cancel(&mut self) {}
}

/// `flow` as the run a step's `open` answers.
pub fn into_run<F: Flow>(flow: F) -> Object<dyn Run> {
    Adapter(flow).into_object()
}

/// The units of a slot read once, so a [`Flow`] sees only batches.
struct Adapter<F>(F);

impl<F: Flow> Adapter<F> {
    fn batch(units: &mut [u8]) -> Result<Batch<'_>, ProviderError> {
        crate::raw::batch_of_slot(units).map_err(|_| {
            crate::error::bad_value("a slot of units is not a whole number of aligned units")
        })
    }
}

impl<F: Flow> Run for Adapter<F> {
    fn poll(&mut self) -> Result<u32, ProviderError> {
        Ok(self.0.poll())
    }

    fn offer(&mut self, input: u32, units: &mut [u8]) -> Result<u64, ProviderError> {
        let mut batch = Self::batch(units)?;
        self.0.offer(input, &mut batch)
    }

    fn pull(&mut self, output: u32, units: &mut [u8]) -> Result<u64, ProviderError> {
        let mut batch = Self::batch(units)?;
        self.0.pull(output, &mut batch)
    }

    fn end(&mut self, input: u32) -> Result<(), ProviderError> {
        self.0.end(input)
    }

    fn outputs(&mut self) -> Result<u32, ProviderError> {
        Ok(self.0.outputs())
    }

    fn describe(&mut self, output: u32) -> Result<Map, ProviderError> {
        self.0.describe(output)
    }

    fn progress(&mut self) -> Result<Progress, ProviderError> {
        Ok(self.0.progress())
    }

    fn cancel(&mut self) -> Result<(), ProviderError> {
        self.0.cancel();
        Ok(())
    }
}

/// A run a caller drives, moving its own [`Slots`].
pub struct RunHandle {
    run: Object<dyn Run>,
}

impl core::fmt::Debug for RunHandle {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RunHandle").finish_non_exhaustive()
    }
}

/// What one move answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Moved {
    /// How many units moved.
    pub count: u32,
    /// The output ended.
    pub ended: bool,
    /// The output's description changed.
    pub changed: bool,
    /// The input takes nothing more now.
    pub full: bool,
}

impl Moved {
    fn of(answer: u64) -> Moved {
        Moved {
            count: moved::count(answer),
            ended: answer & moved::ENDED != 0,
            changed: answer & moved::CHANGED != 0,
            full: answer & moved::FULL != 0,
        }
    }
}

impl RunHandle {
    /// Drives `run`.
    pub fn new(run: Object<dyn Run>) -> RunHandle {
        RunHandle { run }
    }

    /// What holds now.
    ///
    /// # Errors
    ///
    /// The run failed.
    pub fn poll(&mut self) -> Result<u32, ProviderError> {
        self.run.poll()
    }

    /// Offers the units of `slots` to `input`, from the front; those it takes leave `slots`, the rest stay, moved to
    /// the front.
    ///
    /// # Errors
    ///
    /// The run failed; the units it did not take are still in `slots`.
    pub fn offer(&mut self, input: u32, slots: &mut Slots) -> Result<Moved, ProviderError> {
        slots.compact();
        let answer = self.run.offer(input, slots.as_bytes_mut());
        slots.compact();
        answer.map(Moved::of)
    }

    /// Fills the empty slots of `slots` (and those lent) from `output`.
    ///
    /// # Errors
    ///
    /// The run failed.
    pub fn pull(&mut self, output: u32, slots: &mut Slots) -> Result<Moved, ProviderError> {
        slots.compact();
        let answer = self.run.pull(output, slots.as_bytes_mut());
        answer.map(Moved::of)
    }

    /// No more input on `input`.
    ///
    /// # Errors
    ///
    /// The run failed.
    pub fn end(&mut self, input: u32) -> Result<(), ProviderError> {
        self.run.end(input)
    }

    /// How many outputs there are now.
    ///
    /// # Errors
    ///
    /// The run failed.
    pub fn outputs(&mut self) -> Result<u32, ProviderError> {
        self.run.outputs()
    }

    /// Output `output`'s description now.
    ///
    /// # Errors
    ///
    /// The run failed, or has no such output.
    pub fn describe(&mut self, output: u32) -> Result<Map, ProviderError> {
        self.run.describe(output)
    }

    /// How far it is.
    ///
    /// # Errors
    ///
    /// The run failed.
    pub fn progress(&mut self) -> Result<Progress, ProviderError> {
        self.run.progress()
    }

    /// Ends it now.
    ///
    /// # Errors
    ///
    /// The run failed while ending.
    pub fn cancel(&mut self) -> Result<(), ProviderError> {
        self.run.cancel()
    }
}

/// A [`Signal`] that calls a function.
pub fn signal(wake: impl Fn() + Send + Sync + 'static) -> Object<dyn Signal> {
    Waking(Arc::new(wake)).into_object()
}

struct Waking(Arc<dyn Fn() + Send + Sync>);

impl Signal for Waking {
    fn wake(&self) {
        (self.0)();
    }
}

/// A signal nothing listens to: for a caller that asks a run at its own pace.
pub fn no_signal() -> Object<dyn Signal> {
    signal(|| {})
}
