//! The side of a run its caller holds: short locks on what the run's own thread takes and gives, never a call of the
//! system's.

#![forbid(unsafe_code)]

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::time::Duration;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use cibucan::guatiao::library::{Object, ProviderError};
use cibucan::guatiao::{Map, Value};
use cibucan::model::{Ask, Progress, request};
use cibucan::unit::{Batch, Unit};
use cibucan::{Flow, Signal, error, moved, readiness};
use cibucan_media::PacketDescription;

use super::system::Event;
use crate::bitstream::Codec;
use crate::fault::Fault;

/// What waits for the run's thread before it takes no more packets. A request or a change of description is taken
/// all the same: a caller cannot be told to hold one back.
const INPUT: usize = 4;

/// How long a dropped run waits for its thread, which may be inside the graphics driver. Past it the thread is left
/// to end by itself: it holds nothing of the caller's but the signal.
const PATIENCE: Duration = Duration::from_secs(5);

/// What the caller said, in the order it was said.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)] // Boxing a packet's unit would allocate for every one.
pub(crate) enum Item {
    Packet(Unit),
    Described(Box<PacketDescription>),
    GiveHeld,
}

/// A picture to be pulled, and the description it is the first of.
#[derive(Debug)]
pub(crate) struct Ready {
    pub unit: Unit,
    pub description: Option<Map>,
}

#[derive(Debug, Default)]
struct State {
    input: VecDeque<Item>,
    ended: bool,
    stopped: bool,
    ready: VecDeque<Ready>,
    description: Option<Map>,
    asks: Vec<Ask>,
    /// Nothing more will be ready.
    finished: bool,
    fault: Option<Fault>,
    progress: Progress,
    /// The thread is gone.
    gone: bool,
}

/// What a run's caller and its thread share.
pub(crate) struct Shared {
    state: Mutex<State>,
    left: Condvar,
    /// Wakes the run's thread.
    pub(crate) wake: Arc<Event>,
    signal: Object<dyn Signal>,
}

impl core::fmt::Debug for Shared {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Shared").finish_non_exhaustive()
    }
}

/// The thread's side.
impl Shared {
    pub(crate) fn new(signal: Object<dyn Signal>) -> Result<Shared, Fault> {
        Ok(Shared {
            state: Mutex::new(State::default()),
            left: Condvar::new(),
            wake: Arc::new(Event::new()?),
            signal,
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn stopped(&self) -> bool {
        self.lock().stopped
    }

    /// The caller said there is no more input, and all of it was taken.
    pub(crate) fn ended(&self) -> bool {
        let state = self.lock();
        state.ended && state.input.is_empty()
    }

    pub(crate) fn next(&self) -> Option<Item> {
        let item = self.lock().input.pop_front();
        if item.is_some() {
            self.signal.wake();
        }
        item
    }

    /// Pictures not pulled yet.
    pub(crate) fn ready(&self) -> usize {
        self.lock().ready.len()
    }

    pub(crate) fn give(&self, ready: Ready) {
        let mut state = self.lock();
        if state.stopped {
            // Let go outside the lock: giving a unit back runs its owner's code.
            drop(state);
            return;
        }
        state.ready.push_back(ready);
        drop(state);
        self.signal.wake();
    }

    pub(crate) fn ask(&self, name: &str) {
        self.lock().asks.push(Ask {
            input: 0,
            name: name.into(),
            value: Value::null(),
        });
        self.signal.wake();
    }

    /// Nothing more comes: the first to say so says why.
    pub(crate) fn finish(&self, fault: Option<Fault>) {
        let mut state = self.lock();
        if !state.finished {
            state.finished = true;
            state.fault = fault;
        }
        drop(state);
        self.signal.wake();
    }

    /// The last thing the thread does.
    pub(crate) fn leave(&self) {
        self.lock().gone = true;
        self.left.notify_all();
    }

    /// Ends the run and gives back what waits in it, both ways.
    pub(crate) fn stop(&self) {
        let mut state = self.lock();
        state.stopped = true;
        state.finished = true;
        let input = core::mem::take(&mut state.input);
        let ready = core::mem::take(&mut state.ready);
        drop(state);
        drop((input, ready));
        self.wake.set();
    }

    /// Waits for the thread to be gone, as long as [`PATIENCE`].
    pub(crate) fn wait_gone(&self) {
        let state = self.lock();
        let _ = self
            .left
            .wait_timeout_while(state, PATIENCE, |state| !state.gone);
    }
}

/// A run as its caller drives it.
#[derive(Debug)]
pub(crate) struct Decoding {
    shared: Arc<Shared>,
    codec: Codec,
}

impl Decoding {
    pub(crate) fn new(shared: Arc<Shared>, codec: Codec) -> Decoding {
        Decoding { shared, codec }
    }

    fn only(which: u32, what: &str) -> Result<(), ProviderError> {
        if which == 0 {
            return Ok(());
        }
        Err(error::not_found(&alloc::format!(
            "a decoder has one {what}, numbered 0"
        )))
    }
}

impl Drop for Decoding {
    fn drop(&mut self) {
        self.shared.stop();
        self.shared.wait_gone();
    }
}

impl Flow for Decoding {
    fn poll(&mut self) -> u32 {
        let state = self.shared.lock();
        let mut now = 0;
        if !state.ready.is_empty() || state.finished {
            now |= readiness::OUTPUT;
        }
        if state
            .ready
            .front()
            .is_some_and(|ready| ready.description.is_some())
        {
            now |= readiness::CHANGED;
        }
        if state.finished {
            if state.ready.is_empty() && state.fault.is_none() {
                now |= readiness::ENDED;
            }
        } else if !state.ended && state.input.len() < INPUT {
            now |= readiness::ROOM;
        }
        if !state.asks.is_empty() {
            now |= readiness::ASKS;
        }
        now
    }

    fn offer(&mut self, input: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError> {
        Decoding::only(input, "input")?;
        let mut state = self.shared.lock();
        if let Some(fault) = &state.fault {
            return Err(fault.clone().into());
        }
        let mut count = 0;
        while state.input.len() < INPUT && !state.ended && !state.finished {
            let Some(unit) = units.take(count) else {
                break;
            };
            state.input.push_back(Item::Packet(unit));
            count += 1;
        }
        state.progress.taken += count as u64;
        let mut answer = count as u64;
        if state.input.len() >= INPUT || state.finished {
            answer |= moved::FULL;
        }
        if !state.asks.is_empty() {
            answer |= moved::ASKS;
        }
        drop(state);
        if count > 0 {
            self.shared.wake.set();
        }
        Ok(answer)
    }

    fn pull(&mut self, output: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError> {
        Decoding::only(output, "output")?;
        let room = (0..units.capacity())
            .filter(|at| !units.is_filled(*at))
            .count();
        let (mut count, mut answer) = (0, 0);
        while count < room {
            let mut state = self.shared.lock();
            // A batch is of one description: the first picture of another begins the next.
            let next = state.ready.front();
            if next.is_none_or(|ready| count > 0 && ready.description.is_some()) {
                break;
            }
            let Some(ready) = state.ready.pop_front() else {
                break;
            };
            if let Some(description) = ready.description {
                state.description = Some(description);
                answer |= moved::CHANGED;
            }
            state.progress.given += 1;
            state.progress.position = Some(ready.unit.start());
            // Outside the lock: a lent slot's unit is given back for this one, and that runs its owner's code.
            drop(state);
            // There is room: it was counted.
            let _ = units.put(ready.unit);
            count += 1;
        }
        let state = self.shared.lock();
        if state.finished && state.ready.is_empty() {
            match &state.fault {
                // What was decoded before it is given first.
                Some(fault) if count == 0 => return Err(fault.clone().into()),
                Some(_) => {}
                None => answer |= moved::ENDED,
            }
        }
        if !state.asks.is_empty() {
            answer |= moved::ASKS;
        }
        drop(state);
        if count > 0 {
            self.shared.wake.set();
        }
        Ok(answer | count as u64)
    }

    fn end(&mut self, input: u32) -> Result<(), ProviderError> {
        Decoding::only(input, "input")?;
        self.shared.lock().ended = true;
        self.shared.wake.set();
        Ok(())
    }

    fn outputs(&mut self) -> u32 {
        1
    }

    fn describe(&mut self, output: u32) -> Result<Map, ProviderError> {
        Decoding::only(output, "output")?;
        let state = self.shared.lock();
        // Before the first picture is pulled, its description is the only one there is.
        state
            .description
            .as_ref()
            .or_else(|| {
                state
                    .ready
                    .front()
                    .and_then(|ready| ready.description.as_ref())
            })
            .cloned()
            .ok_or_else(|| error::not_found("no picture has been decoded yet"))
    }

    fn progress(&mut self) -> Progress {
        self.shared.lock().progress.clone()
    }

    fn cancel(&mut self) {
        self.shared.stop();
    }

    fn described(&mut self, input: u32, description: &Map) -> Result<(), ProviderError> {
        Decoding::only(input, "input")?;
        let packets = crate::packets_of(description)?;
        if Codec::of(&packets.codec) != Some(self.codec) {
            return Err(error::unsupported(&alloc::format!(
                "this run decodes {}, not `{}`",
                self.codec.spoken(),
                packets.codec
            )));
        }
        let mut state = self.shared.lock();
        if !state.finished {
            state.input.push_back(Item::Described(Box::new(packets)));
        }
        drop(state);
        self.shared.wake.set();
        Ok(())
    }

    fn ask(&mut self, output: u32, name: &str, _value: &Value) -> Result<(), ProviderError> {
        Decoding::only(output, "output")?;
        if name != request::GIVE_HELD {
            return Err(error::unsupported(&alloc::format!(
                "a decoder does not know the request `{name}`"
            )));
        }
        let mut state = self.shared.lock();
        if !state.finished {
            state.input.push_back(Item::GiveHeld);
        }
        drop(state);
        self.shared.wake.set();
        Ok(())
    }

    fn asking(&mut self) -> Vec<Ask> {
        core::mem::take(&mut self.shared.lock().asks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stopped_run_takes_nothing_and_has_ended() {
        let shared = Arc::new(Shared::new(cibucan::flow::no_signal()).expect("an event"));
        shared.leave();
        let mut run = Decoding::new(Arc::clone(&shared), Codec::H264);
        assert_eq!(run.poll(), readiness::ROOM);
        shared.stop();
        assert_eq!(run.poll(), readiness::OUTPUT | readiness::ENDED);
        let mut slots = cibucan::Slots::new(1);
        let answer = run.pull(0, &mut Batch::of(&mut slots)).expect("answers");
        assert_eq!(answer, moved::ENDED);
        let _ = slots.put(cibucan::unit::unit_of_vec(alloc::vec![1]));
        let answer = run.offer(0, &mut Batch::of(&mut slots)).expect("answers");
        assert_eq!(moved::count(answer), 0);
        assert_eq!(slots.filled(), 1);
    }
}
