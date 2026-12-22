//! For tests: a pass-through step, a queue any test flow is built on, a mock device whose surfaces are ready late,
//! feeds and drains that count, and the contract suite every step runs. Never needed by a step at run time.

#![forbid(unsafe_code)]

use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use guatiao::Map;
use guatiao::library::{Object, ProviderError};

use crate::flow::{Flow, into_run};
use crate::kinds::{Run, Signal, Step, moved, readiness};
use crate::model::{Cost, Edge, Edges, Input, Open, Output, Progress};
use crate::run::{Drain, Feed, Gone, Waker};
use crate::unit::{Batch, Owner, Part, Pool, RawUnit, Slots, Unit, buffer, flags, unit_of_handle};

/// A bounded queue of units between a run's input and its output: what a test flow is built on. Made once; moving
/// units through it allocates nothing.
#[derive(Debug)]
pub struct Queue {
    units: VecDeque<Unit>,
    room: usize,
    ended: bool,
    signal: Object<dyn Signal>,
    taken: u64,
    given: u64,
}

impl Queue {
    /// A queue of `room` units that wakes `signal`.
    pub fn new(room: usize, signal: Object<dyn Signal>) -> Queue {
        Queue {
            units: VecDeque::with_capacity(room.max(1)),
            room: room.max(1),
            ended: false,
            signal,
            taken: 0,
            given: 0,
        }
    }

    /// Takes units from the front of `batch`, through `each`, while there is room.
    pub fn offer(&mut self, batch: &mut Batch<'_>, mut each: impl FnMut(Unit) -> Unit) -> u64 {
        let mut count = 0u64;
        for at in 0..batch.capacity() {
            if self.units.len() >= self.room {
                break;
            }
            let Some(unit) = batch.take(at) else { break };
            self.units.push_back(each(unit));
            count += 1;
        }
        self.taken += count;
        if count > 0 {
            self.signal.wake();
        }
        let full = if self.units.len() >= self.room {
            moved::FULL
        } else {
            0
        };
        count | full
    }

    /// Fills the empty slots of `batch`; answers how many, with `ENDED` once the input ended and all is out.
    pub fn pull(&mut self, batch: &mut Batch<'_>) -> u64 {
        let mut count = 0u64;
        for at in 0..batch.capacity() {
            if batch.is_filled(at) {
                continue;
            }
            let Some(unit) = self.units.pop_front() else {
                break;
            };
            if let Err(unit) = batch.put_at(at, unit) {
                self.units.push_front(unit);
                break;
            }
            count += 1;
        }
        self.given += count;
        if count > 0 {
            self.signal.wake();
        }
        let ended = if self.ended && self.units.is_empty() {
            moved::ENDED
        } else {
            0
        };
        count | ended
    }

    /// No more input.
    pub fn end(&mut self) {
        self.ended = true;
        self.signal.wake();
    }

    /// What holds now.
    pub fn poll(&self) -> u32 {
        let mut bits = 0;
        if !self.units.is_empty() || self.ended {
            bits |= readiness::OUTPUT;
        }
        if self.units.len() < self.room && !self.ended {
            bits |= readiness::ROOM;
        }
        if self.ended && self.units.is_empty() {
            bits |= readiness::ENDED;
        }
        bits
    }

    /// How far it is.
    pub fn progress(&self) -> Progress {
        Progress {
            taken: self.taken,
            given: self.given,
            ..Progress::default()
        }
    }

    /// Gives back everything it holds.
    pub fn clear(&mut self) {
        self.units.clear();
        self.ended = true;
    }
}

/// A run that hands each unit on as it came.
#[derive(Debug)]
pub struct PassFlow {
    queue: Queue,
    description: Map,
}

impl PassFlow {
    /// Passes a flow described by `description`, holding up to `room` units.
    pub fn new(description: Map, room: usize, signal: Object<dyn Signal>) -> PassFlow {
        PassFlow {
            queue: Queue::new(room, signal),
            description,
        }
    }
}

impl Flow for PassFlow {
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

    fn describe(&mut self, output: u32) -> Result<Map, ProviderError> {
        match output {
            0 => Ok(self.description.clone()),
            _ => Err(crate::error::not_found("a pass-through has one output")),
        }
    }

    fn progress(&mut self) -> Progress {
        self.queue.progress()
    }

    fn cancel(&mut self) {
        self.queue.clear();
    }
}

/// A step that passes a flow of one form through unchanged.
#[derive(Debug, Clone)]
pub struct PassStep {
    /// The form it passes.
    pub form: String,
    /// Its edge's name.
    pub name: String,
    /// The group it joins.
    pub joins: Option<String>,
    /// What it costs.
    pub cost: f32,
}

impl PassStep {
    /// Passes `form`.
    pub fn new(form: &str) -> PassStep {
        PassStep {
            form: form.to_string(),
            name: "pass".to_string(),
            joins: None,
            cost: 1.0,
        }
    }
}

impl Step for PassStep {
    fn edges(&self) -> Result<Edges, ProviderError> {
        Ok(Edges {
            step: "pass".to_string(),
            edges: alloc::vec![Edge {
                name: self.name.clone(),
                takes: alloc::vec![Input::of(&self.form)],
                gives: alloc::vec![Output::of(&self.form).keeping(0)],
                cost: Cost {
                    per_unit: self.cost,
                    ..Cost::default()
                },
                streams: true,
                joins: self.joins.clone(),
                ..Edge::default()
            }],
            why: None,
        })
    }

    fn open(
        &self,
        open: Open,
        signal: Object<dyn Signal>,
    ) -> Result<Object<dyn Run>, ProviderError> {
        let description = open
            .inputs
            .first()
            .map(|flow| flow.description.clone())
            .unwrap_or_default();
        Ok(into_run(PassFlow::new(description, 16, signal)))
    }
}

/// A feed of `count` units from a pool of `size`-byte buffers, each filled with its number's low byte, the last
/// marked [`LAST`](flags::LAST). Waits for the pool when every buffer is out.
#[derive(Debug)]
pub struct PoolFeed {
    pool: Pool,
    waiting: Arc<Mutex<Option<Waker>>>,
    sent: u64,
    count: u64,
    len: usize,
}

impl PoolFeed {
    /// `count` units of `len` bytes from a pool of `buffers` buffers.
    pub fn new(buffers: usize, len: usize, count: u64) -> PoolFeed {
        let waiting: Arc<Mutex<Option<Waker>>> = Arc::new(Mutex::new(None));
        let told = Arc::clone(&waiting);
        let pool = Pool::with_return(
            buffers,
            len,
            Arc::new(move || {
                if let Some(waker) = told.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
                    waker.wake();
                }
            }),
        );
        PoolFeed {
            pool,
            waiting,
            sent: 0,
            count,
            len,
        }
    }

    /// How many of its buffers are out: zero once every unit was given back.
    pub fn out(&self) -> Arc<dyn Fn() -> usize + Send + Sync> {
        let pool = self.pool.share();
        Arc::new(move || pool.out())
    }
}

impl Feed for PoolFeed {
    fn feed(&mut self, out: &mut Slots, waker: &Waker) -> Result<bool, ProviderError> {
        {
            let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
            if waiting.is_none() {
                *waiting = Some(waker.clone());
            }
        }
        while self.sent < self.count && !out.is_full() {
            let Some(mut unit) = self.pool.take() else {
                break;
            };
            let byte = self.sent as u8;
            if let Some(bytes) = unit.bytes_mut(0) {
                bytes[..self.len].fill(byte);
            }
            unit.set_len(0, self.len as u64);
            unit.set_place(self.sent as i64, 1);
            let mut set = flags::BEGINS;
            if self.sent + 1 == self.count {
                set |= flags::LAST;
            }
            unit.set_flags(set);
            self.sent += 1;
            if let Err(unit) = out.put(unit) {
                drop(unit);
                break;
            }
        }
        Ok(self.sent < self.count)
    }
}

/// A drain that counts what it is given and keeps nothing, or gives up after `stop_after` units (its reader gone).
#[derive(Debug, Clone, Default)]
pub struct CountingDrain {
    /// Units taken.
    pub units: Arc<AtomicU64>,
    /// The sum of every byte taken, to check what came through.
    pub sum: Arc<AtomicU64>,
    /// Outputs ended.
    pub ended: Arc<AtomicU64>,
    /// The output each unit came from, in order, when kept.
    pub outputs: Arc<Mutex<Vec<u32>>>,
    /// After this many units the reader is gone.
    pub stop_after: Option<u64>,
    /// The flags of the last unit.
    pub last_flags: Arc<AtomicU64>,
}

impl Drain for CountingDrain {
    fn take(&mut self, output: u32, unit: Unit) -> Result<(), Gone> {
        let had = self.units.fetch_add(1, Ordering::AcqRel);
        if self.stop_after.is_some_and(|most| had >= most) {
            return Err(Gone);
        }
        if let Some(bytes) = unit.bytes(0) {
            let sum: u64 = bytes.iter().map(|byte| u64::from(*byte)).sum();
            self.sum.fetch_add(sum, Ordering::AcqRel);
        }
        self.last_flags
            .store(u64::from(unit.flags()), Ordering::Release);
        if let Ok(mut outputs) = self.outputs.try_lock()
            && outputs.len() < outputs.capacity()
        {
            outputs.push(output);
        }
        Ok(())
    }

    fn end(&mut self, _output: u32) {
        self.ended.fetch_add(1, Ordering::AcqRel);
    }
}

/// A mock device: surfaces that are ready only after they are asked a number of times, counted while out.
#[derive(Debug, Default)]
pub struct MockDevice {
    /// Surfaces out now.
    pub out: AtomicI64,
    /// Surfaces made.
    pub made: AtomicU64,
    /// How often a surface was asked before it was ready.
    pub early: AtomicU64,
    /// How many asks a surface needs before it is ready.
    pub late_by: AtomicUsize,
    /// Whether its surfaces may be shared: each share counts as one more out.
    pub shares: core::sync::atomic::AtomicBool,
}

/// The surface kind of [`MockDevice`].
pub const MOCK_SURFACE: &str = "mock.surface";

/// A surface's own count of asks, kept in its part's `offset`'s place: the token says which.
#[derive(Debug, Default)]
struct Asks(Mutex<Vec<usize>>);

/// The owner of a [`MockDevice`]'s surfaces.
#[derive(Debug)]
pub struct MockSurfaces {
    device: Arc<MockDevice>,
    asks: Asks,
}

impl Owner for MockSurfaces {
    fn release(&self, _unit: &RawUnit) {
        self.device.out.fetch_sub(1, Ordering::AcqRel);
    }

    fn ready(&self, unit: &RawUnit) -> i32 {
        let mut asks = self.asks.0.lock().unwrap_or_else(PoisonError::into_inner);
        let at = unit.token as usize;
        if at >= asks.len() {
            return 1;
        }
        asks[at] += 1;
        if asks[at] > self.device.late_by.load(Ordering::Acquire) {
            1
        } else {
            self.device.early.fetch_add(1, Ordering::AcqRel);
            0
        }
    }

    fn share(&self, unit: &RawUnit) -> Option<RawUnit> {
        if !self.device.shares.load(Ordering::Acquire) {
            return None;
        }
        self.device.out.fetch_add(1, Ordering::AcqRel);
        Some(*unit)
    }
}

impl MockDevice {
    /// A device whose surfaces are ready after `late_by` asks.
    pub fn new(late_by: usize) -> Arc<MockDevice> {
        Arc::new(MockDevice {
            late_by: AtomicUsize::new(late_by),
            ..MockDevice::default()
        })
    }

    /// The owner its surfaces are given back to, with room to count asks for `most` surfaces.
    pub fn surfaces(self: &Arc<MockDevice>, most: usize) -> Arc<MockSurfaces> {
        Arc::new(MockSurfaces {
            device: Arc::clone(self),
            asks: Asks(Mutex::new(alloc::vec![0; most])),
        })
    }

    /// A new surface of `owner`, numbered `token` (below the `most` it was made for).
    pub fn surface(&self, owner: &Arc<MockSurfaces>, token: u64) -> Unit {
        self.out.fetch_add(1, Ordering::AcqRel);
        self.made.fetch_add(1, Ordering::AcqRel);
        if let Some(asks) = owner
            .asks
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(token as usize)
        {
            *asks = 0;
        }
        unit_of_handle(owner, buffer::SURFACE, &[Part::EMPTY], 1, token)
    }
}

/// The checks every step passes, for one of its edges: it says what it does, a run answers at once, and cancelling
/// or dropping a run gives back every unit offered to it.
///
/// # Errors
///
/// What failed, for a person.
pub fn suite(step: &dyn Step, open: Open, input: Vec<Unit>) -> Result<(), String> {
    let edges = step
        .edges()
        .map_err(|error| alloc::format!("edges: {error:?}"))?;
    if edges.edges.is_empty() && edges.why.is_none() {
        return Err("a step with no edge says why".to_string());
    }
    for name in &open.edges {
        if !edges.edges.iter().any(|edge| edge.name == *name) {
            return Err(alloc::format!("no edge `{name}`"));
        }
    }
    let woken = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&woken);
    let signal = crate::flow::signal(move || {
        counted.fetch_add(1, Ordering::AcqRel);
    });
    let mut run = crate::flow::RunHandle::new(
        step.open(open, signal)
            .map_err(|error| alloc::format!("open: {error:?}"))?,
    );
    let _ = run
        .poll()
        .map_err(|error| alloc::format!("poll: {error:?}"))?;
    let outputs = run
        .outputs()
        .map_err(|error| alloc::format!("outputs: {error:?}"))?;
    for output in 0..outputs {
        run.describe(output)
            .map_err(|error| alloc::format!("describe {output}: {error:?}"))?;
    }
    let mut slots = Slots::new(input.len().max(1));
    for unit in input {
        let _ = slots.put(unit);
    }
    run.offer(0, &mut slots)
        .map_err(|error| alloc::format!("offer: {error:?}"))?;
    run.cancel()
        .map_err(|error| alloc::format!("cancel: {error:?}"))?;
    drop(run);
    Ok(())
}
