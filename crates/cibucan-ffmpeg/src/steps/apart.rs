//! A part on a thread of its own: what comes after it in a run works while it does. A picture decoded and encoded in
//! turns leaves the encoder's threads waiting for each picture, and the decoder waiting for each of them.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

use cibucan::guatiao::Map;
use cibucan::guatiao::library::ProviderError;
use cibucan::model::Ask;
use cibucan::unit::Unit;

use super::parts::{Part, Telling, Timing, Wake};

/// Units that wait for it before it takes no more.
const IN: usize = 8;
/// Units it made that wait to be taken before it stops: whole pictures, so few.
const OUT: usize = 4;

/// What it was told, in the order it was.
#[expect(
    clippy::large_enum_variant,
    reason = "a line holds a few, and most are units"
)]
enum Told {
    Described(Map),
    Unit(Unit),
    End,
}

#[derive(Default)]
struct State {
    input: VecDeque<Told>,
    output: VecDeque<Unit>,
    /// Whether [`Part::changes`] was answered while nothing waited: what came since is not taken before it is asked
    /// again, or the unit would be of a description its taker was not told of.
    none_told: bool,
    telling: Telling,
    asks: Vec<Ask>,
    timings: Vec<Timing>,
    /// Whether its thread ended: having given everything, unless it `failed`.
    done: bool,
    failed: Option<ProviderError>,
    cancelled: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    wake: Wake,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed
            .wait(state)
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// What it is told next, waited for; `None` once nothing more can come.
    fn next(&self, ended: bool) -> Option<Told> {
        let mut state = self.state();
        loop {
            if state.cancelled {
                return None;
            }
            if let Some(told) = state.input.pop_front() {
                drop(state);
                (self.wake)();
                return Some(told);
            }
            if ended {
                return None;
            }
            state = self.wait(state);
        }
    }

    /// Hands out `unit`, the first of `description` when there is one, once there is room. Whether it is still wanted.
    fn give(&self, description: Option<Map>, unit: Unit) -> bool {
        let mut state = self.state();
        while state.output.len() >= OUT && !state.cancelled {
            state = self.wait(state);
        }
        if state.cancelled {
            return false;
        }
        if let Some(description) = description {
            state.telling.say(description, true);
        }
        state.output.push_back(unit);
        state.telling.made();
        drop(state);
        (self.wake)();
        true
    }
}

/// Says that the thread ended however it does: one that panicked would else be waited for.
struct Leaving(Arc<Shared>);

impl Drop for Leaving {
    fn drop(&mut self) {
        let mut state = self.0.state();
        if !state.done {
            state.done = true;
            state.failed = Some(cibucan::error::internal("a part of the run stopped"));
        }
        drop(state);
        (self.0.wake)();
    }
}

/// A part with one input and one output, on a thread of its own. It answers no request.
pub(crate) struct Apart {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Apart {
    /// `part`, on a thread that calls `wake` whenever it gave something or has room.
    pub(crate) fn new(part: impl Part + 'static, wake: Wake) -> Result<Apart, ProviderError> {
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            changed: Condvar::new(),
            wake,
        });
        let leaving = Leaving(Arc::clone(&shared));
        let thread = std::thread::Builder::new()
            .name("cibucan decode".into())
            .spawn(move || {
                let mut part: Box<dyn Part> = Box::new(part);
                let outcome = work(&mut *part, &leaving.0);
                let timings = part.timings();
                drop(part);
                let mut state = leaving.0.state();
                state.timings = timings;
                state.failed = outcome.err();
                state.done = true;
            })
            .map_err(|why| cibucan::error::internal(&format!("no thread for a part: {why}")))?;
        Ok(Apart {
            shared,
            thread: Some(thread),
        })
    }
}

/// Moves what `part` is told into it and what it makes out of it, until it gave everything or is not wanted.
fn work(part: &mut dyn Part, shared: &Shared) -> Result<(), ProviderError> {
    let mut held = None;
    let mut ended = false;
    let mut seen = None;
    loop {
        loop {
            let changes = part.changes(0);
            let Some(unit) = part.take(0)? else {
                break;
            };
            let first = seen != Some(changes);
            seen = Some(changes);
            let description = first.then(|| part.describe(0)).flatten();
            if !shared.give(description, unit) {
                return Ok(());
            }
        }
        let asks = part.asking();
        if !asks.is_empty() {
            shared.state().asks.extend(asks);
            (shared.wake)();
        }
        if part.ended(0) {
            return Ok(());
        }
        let told = match held.take() {
            Some(unit) => Told::Unit(unit),
            None => match shared.next(ended) {
                Some(told) => told,
                None => return Ok(()),
            },
        };
        match told {
            Told::Described(description) => part.described(0, &description)?,
            Told::Unit(unit) => held = part.put(0, unit)?,
            Told::End => {
                ended = true;
                part.end(0)?;
            }
        }
    }
}

impl Part for Apart {
    fn state(&self) -> alloc::string::String {
        let state = self.shared.state();
        format!(
            "in {} out {} done {} failed {:?}",
            state.input.len(),
            state.output.len(),
            state.done,
            state.failed
        )
    }

    fn described(&mut self, _input: u32, description: &Map) -> Result<(), ProviderError> {
        let told = Told::Described(description.clone());
        self.shared.state().input.push_back(told);
        self.shared.changed.notify_all();
        Ok(())
    }

    fn put(&mut self, _input: u32, unit: Unit) -> Result<Option<Unit>, ProviderError> {
        let mut state = self.shared.state();
        if state.done {
            // It takes no more: why it failed, if it did, is told once what it made was taken.
            return Ok(None);
        }
        if state.input.len() >= IN {
            return Ok(Some(unit));
        }
        state.input.push_back(Told::Unit(unit));
        drop(state);
        self.shared.changed.notify_all();
        Ok(None)
    }

    fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
        self.shared.state().input.push_back(Told::End);
        self.shared.changed.notify_all();
        Ok(())
    }

    fn take(&mut self, _output: u32) -> Result<Option<Unit>, ProviderError> {
        let mut state = self.shared.state();
        if core::mem::take(&mut state.none_told) && !state.output.is_empty() {
            return Ok(None);
        }
        if let Some(unit) = state.output.pop_front() {
            state.telling.taken();
            drop(state);
            self.shared.changed.notify_all();
            return Ok(Some(unit));
        }
        match &state.failed {
            Some(why) => Err(ProviderError::new(why.status, why.message())),
            None => Ok(None),
        }
    }

    fn ended(&self, _output: u32) -> bool {
        let state = self.shared.state();
        state.done && state.failed.is_none() && state.output.is_empty()
    }

    fn describe(&self, _output: u32) -> Option<Map> {
        self.shared.state().telling.describe()
    }

    fn check(&self) -> Result<(), ProviderError> {
        let state = self.shared.state();
        match &state.failed {
            Some(why) if state.output.is_empty() => {
                Err(ProviderError::new(why.status, why.message()))
            }
            _ => Ok(()),
        }
    }

    fn changes(&self, _output: u32) -> u64 {
        let mut state = self.shared.state();
        state.none_told = state.output.is_empty();
        state.telling.changes()
    }

    fn asking(&mut self) -> Vec<Ask> {
        core::mem::take(&mut self.shared.state().asks)
    }

    fn timings(&self) -> Vec<Timing> {
        self.shared.state().timings.clone()
    }
}

impl Drop for Apart {
    fn drop(&mut self) {
        self.shared.state().cancelled = true;
        self.shared.changed.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
