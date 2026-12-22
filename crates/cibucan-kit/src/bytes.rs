//! A byte engine as a step of the core's kind: its abilities as edges from bytes to bytes, and each session as a run.
//!
//! [`ByteStep`] wraps a [`ByteConverter`]. Its edges are [`cibucan_media::edges::edges_of`] its abilities, with the
//! needs it declares; opening one rebuilds the [`Spec`](cibucan_media::Spec) from the open
//! ([`cibucan_media::edges::spec_of`]) and runs the session on a thread of its own, which writes the units offered
//! and reads the output into units of a pool made once. A session answers readiness only to a poll with a
//! timeout, so that thread waits in the session's own poll, at most [`WAIT_MS`] at a time, and the run's signal is
//! called whenever units move: the run itself never waits.

use alloc::collections::VecDeque;
use alloc::string::ToString;
use alloc::sync::Arc;
use alloc::vec::Vec;
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;

use cibucan::guatiao::Map;
use cibucan::guatiao::library::{Object, ProviderError};
use cibucan::kinds::{Run, Signal, Step, moved, readiness as flow_readiness};
use cibucan::model::{Edges, Notice, Open, Progress};
use cibucan::unit::{Batch, Pool, Unit};
use cibucan::{Flow, into_run};
use cibucan_media::kinds::{ByteConverter, Session, readiness};

/// The longest a session's own poll is waited on before the queues are looked at again, in milliseconds.
pub const WAIT_MS: u32 = 10;
/// Units each direction holds.
pub const ROOM: usize = 16;
/// Bytes in each unit of output.
pub const UNIT_BYTES: usize = 64 * 1024;

/// A byte engine as a step.
#[derive(Debug)]
pub struct ByteStep<C> {
    converter: Arc<C>,
}

impl<C: ByteConverter + 'static> ByteStep<C> {
    /// `converter` as a step.
    pub fn new(converter: C) -> ByteStep<C> {
        ByteStep {
            converter: Arc::new(converter),
        }
    }

    /// The engine.
    pub fn converter(&self) -> &C {
        &self.converter
    }
}

impl<C: ByteConverter + 'static> Step for ByteStep<C> {
    fn edges(&self) -> Result<Edges, ProviderError> {
        let abilities = self.converter.abilities()?;
        Ok(cibucan_media::edges::edges_of(
            &abilities,
            &self.converter.needs(),
        ))
    }

    fn open(
        &self,
        open: Open,
        signal: Object<dyn Signal>,
    ) -> Result<Object<dyn Run>, ProviderError> {
        let abilities = self.converter.abilities()?;
        let spec = cibucan_media::edges::spec_of(&open, &abilities)
            .map_err(|why| cibucan::error::bad_value(&why))?;
        let mut session = self.converter.open(spec)?;
        let output = session.info().map(|info| info.output).unwrap_or_default();
        let mut input = open
            .inputs
            .first()
            .map(|flow| flow.description.clone())
            .unwrap_or_default();
        let description = description_of(&mut input, &output);
        SessionFlow::start(session, signal, description).map(into_run)
    }

    fn notices(&self) -> Result<Vec<Notice>, ProviderError> {
        self.converter.notices()
    }
}

/// The output's description: the input's, with what the session says it makes.
fn description_of(input: &mut Map, output: &cibucan_media::Media) -> Map {
    let made = cibucan_media::edges::described(output).description;
    let mut description = core::mem::take(input);
    for entry in made.iter() {
        description.set(entry.key(), entry.value().clone());
    }
    description
}

struct State {
    input: VecDeque<Unit>,
    input_ended: bool,
    output: VecDeque<Unit>,
    output_ended: bool,
    failed: Option<ProviderError>,
    cancelled: bool,
    taken: u64,
    given: u64,
}

struct Shared {
    state: Mutex<State>,
    signal: Object<dyn Signal>,
    changed: Condvar,
}

/// A session run on a thread of its own, as a run.
struct SessionFlow {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    description: Map,
}

impl SessionFlow {
    fn start(
        session: Object<dyn Session>,
        signal: Object<dyn Signal>,
        description: Map,
    ) -> Result<SessionFlow, ProviderError> {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                input: VecDeque::with_capacity(ROOM),
                input_ended: false,
                output: VecDeque::with_capacity(ROOM),
                output_ended: false,
                failed: None,
                cancelled: false,
                taken: 0,
                given: 0,
            }),
            signal,
            changed: Condvar::new(),
        });
        let pool = Pool::new(ROOM + 2, UNIT_BYTES);
        let pumped = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("cibucan byte session".to_string())
            .spawn(move || pump(session, &pumped, &pool))
            .map_err(|_| cibucan::error::internal("the session's thread could not be started"))?;
        Ok(SessionFlow {
            shared,
            thread: Some(thread),
            description,
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Moves units between the queues and the session until it ends, fails or is cancelled.
fn pump(mut session: Object<dyn Session>, shared: &Shared, pool: &Pool) {
    let mut writing: Option<(Unit, usize)> = None;
    let mut ended_input = false;
    let fail = |error: ProviderError| {
        shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .failed = Some(error);
        shared.signal.wake();
    };
    loop {
        let (cancelled, input_ended) = {
            let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            if writing.is_none()
                && let Some(unit) = state.input.pop_front()
            {
                writing = Some((unit, 0));
            }
            (state.cancelled, state.input_ended)
        };
        if cancelled {
            let _ = session.close();
            return;
        }
        let mut moved_any = false;
        if let Some((unit, at)) = writing.as_mut() {
            let bytes = unit.bytes(0).unwrap_or(&[]);
            if *at < bytes.len() {
                match session.write(&bytes[*at..]) {
                    Ok(taken) if taken > 0 => {
                        *at += usize::try_from(taken).unwrap_or(0);
                        moved_any = true;
                    }
                    Ok(_) => {}
                    Err(error) => return fail(error),
                }
            }
            if *at >= bytes.len() {
                writing = None;
                shared.signal.wake();
                moved_any = true;
            }
        } else if input_ended && !ended_input {
            if let Err(error) = session.end_input() {
                return fail(error);
            }
            ended_input = true;
        }
        let room = shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .output
            .len()
            < ROOM;
        if room && let Some(mut unit) = pool.take() {
            let read = match unit.bytes_mut(0) {
                Some(bytes) => session.read(bytes),
                None => Ok(0),
            };
            match read {
                Ok(count) if count > 0 => {
                    unit.set_len(0, count as u64);
                    let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
                    state.output.push_back(unit);
                    drop(state);
                    shared.signal.wake();
                    moved_any = true;
                }
                Ok(_) => drop(unit),
                Err(error) => return fail(error),
            }
        }
        if moved_any {
            continue;
        }
        let mut interest = readiness::READABLE;
        if writing.is_some() {
            interest |= readiness::WRITABLE;
        }
        match session.poll(interest, WAIT_MS) {
            Ok(bits) if bits & readiness::ENDED != 0 && bits & readiness::READABLE == 0 => {
                let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
                state.output_ended = true;
                drop(state);
                shared.signal.wake();
                // Wait for the run to be dropped or cancelled, holding the session until then.
                let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
                while !state.cancelled {
                    state = shared
                        .changed
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                return;
            }
            Ok(_) => {}
            Err(error) => return fail(error),
        }
    }
}

impl Flow for SessionFlow {
    fn poll(&mut self) -> u32 {
        let state = self.state();
        let mut bits = 0;
        if !state.output.is_empty() || state.output_ended {
            bits |= flow_readiness::OUTPUT;
        }
        if state.input.len() < ROOM && !state.input_ended {
            bits |= flow_readiness::ROOM;
        }
        if state.output_ended && state.output.is_empty() {
            bits |= flow_readiness::ENDED;
        }
        bits
    }

    fn offer(&mut self, _input: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError> {
        let mut state = self.state();
        if let Some(error) = &state.failed {
            return Err(ProviderError::new(error.status, error.message()));
        }
        let mut count = 0u64;
        for at in 0..units.capacity() {
            if state.input.len() >= ROOM {
                break;
            }
            let Some(unit) = units.take(at) else { break };
            state.input.push_back(unit);
            count += 1;
        }
        state.taken += count;
        let full = if state.input.len() >= ROOM {
            moved::FULL
        } else {
            0
        };
        Ok(count | full)
    }

    fn pull(&mut self, _output: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError> {
        let mut state = self.state();
        if let Some(error) = &state.failed {
            return Err(ProviderError::new(error.status, error.message()));
        }
        let mut count = 0u64;
        for at in 0..units.capacity() {
            if units.is_filled(at) {
                continue;
            }
            let Some(unit) = state.output.pop_front() else {
                break;
            };
            if let Err(unit) = units.put_at(at, unit) {
                state.output.push_front(unit);
                break;
            }
            count += 1;
        }
        state.given += count;
        let ended = if state.output_ended && state.output.is_empty() {
            moved::ENDED
        } else {
            0
        };
        Ok(count | ended)
    }

    fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
        self.state().input_ended = true;
        Ok(())
    }

    fn outputs(&mut self) -> u32 {
        1
    }

    fn describe(&mut self, output: u32) -> Result<Map, ProviderError> {
        match output {
            0 => Ok(self.description.clone()),
            _ => Err(cibucan::error::not_found("a byte session has one output")),
        }
    }

    fn progress(&mut self) -> Progress {
        let state = self.state();
        Progress {
            taken: state.taken,
            given: state.given,
            ..Progress::default()
        }
    }

    fn cancel(&mut self) {
        let mut state = self.state();
        state.cancelled = true;
        state.input.clear();
        state.output.clear();
        drop(state);
        self.shared.changed.notify_all();
    }
}

impl Drop for SessionFlow {
    fn drop(&mut self) {
        self.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
