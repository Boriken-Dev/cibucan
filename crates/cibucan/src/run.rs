//! Runs a chain of opened runs on threads.
//!
//! Each run, each [`Feed`] and each [`Drain`] has a thread. Units pass between them through bounded queues made once,
//! so a running chain allocates nothing. A thread with nothing to do waits on its own [`Waker`], which a run's
//! [`Signal`], a neighbour taking from or giving to a queue, or a pool given a buffer back wakes: nothing polls on a
//! timer. A full queue stops its producer, which stops taking input, back to the feed; a live chain
//! ([`Options::live`]) drops the oldest unit instead, marking the next one [`GAP`](crate::unit::flags::GAP).
//!
//! One output taken by several (stages or drains) is a tee: each taker has its own queue and goes at its own pace
//! within its depth, and gets its own unit, [`share`](crate::unit::Unit::share)d from the one made, or a copy when
//! its owner cannot share (memory only: a unit that can be neither ends the chain, failed). A taker whose queue is
//! full holds the others back once their queues are full too, never more.
//!
//! However it ends (finished, cancelled, a run failing in the middle, a drain gone), every thread stops, every run
//! is cancelled and dropped, and every unit held in a queue or a slot is given back.

#![forbid(unsafe_code)]

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;

use guatiao::library::{Object, ProviderError};

use crate::flow::RunHandle;
use crate::kinds::{Run, Signal};
use crate::plan::Source;
use crate::unit::{Slots, Unit, flags};

/// What a thread of a chain waits on, and what wakes it. Cheap to clone; waking never allocates.
#[derive(Clone, Default)]
pub struct Waker {
    inner: Arc<WakerInner>,
}

#[derive(Default)]
struct WakerInner {
    generation: Mutex<u64>,
    changed: Condvar,
}

impl core::fmt::Debug for Waker {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Waker").finish_non_exhaustive()
    }
}

impl Waker {
    /// A waker nobody has woken.
    pub fn new() -> Waker {
        Waker::default()
    }

    /// Wakes whoever waits on it, or the next wait if nobody does yet.
    pub fn wake(&self) {
        let mut generation = self
            .inner
            .generation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *generation = generation.wrapping_add(1);
        drop(generation);
        self.inner.changed.notify_all();
    }

    /// What a later [`wait`](Waker::wait) compares with.
    pub fn generation(&self) -> u64 {
        *self
            .inner
            .generation
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until woken after `seen` was read; at once if it already was.
    pub fn wait(&self, seen: u64) {
        let generation = self
            .inner
            .generation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let _unused = self
            .inner
            .changed
            .wait_while(generation, |now| *now == seen)
            .unwrap_or_else(PoisonError::into_inner);
    }

    /// The [`Signal`] a step's `open` is given: it wakes this.
    pub fn signal(&self) -> Object<dyn Signal> {
        let waker = self.clone();
        crate::flow::signal(move || waker.wake())
    }
}

/// Where a chain's units come from: a file, a socket, a device. Called from its own thread.
pub trait Feed: Send {
    /// Puts units in the empty slots of `out`, as many as it has now, and answers whether more will come. With
    /// nothing now and more to come, it arranges for `waker` to be woken (a pool's return, a reader) and answers 0
    /// units; the thread then waits.
    ///
    /// # Errors
    ///
    /// Reading failed: the chain ends, failed.
    fn feed(&mut self, out: &mut Slots, waker: &Waker) -> Result<bool, ProviderError>;
}

/// Where a chain's units go. Called from its own thread.
pub trait Drain: Send {
    /// Takes a unit of output `output`.
    ///
    /// # Errors
    ///
    /// [`Gone`]: the reader went away, and the chain ends.
    fn take(&mut self, output: u32, unit: Unit) -> Result<(), Gone>;

    /// Output `output` has ended.
    fn end(&mut self, output: u32) {
        let _ = output;
    }
}

/// The reader of a [`Drain`] went away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gone;

/// How a chain is run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// Units each queue between two threads holds.
    pub depth: usize,
    /// Units moved in one call.
    pub batch: usize,
    /// Live: a full queue drops its oldest unit rather than stopping its producer.
    pub live: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            depth: 8,
            batch: 8,
            live: false,
        }
    }
}

/// How a chain ended.
#[derive(Debug)]
#[non_exhaustive]
pub enum Ended {
    /// Every output ended.
    Finished,
    /// [`Running::cancel`] was called.
    Cancelled,
    /// A run or a feed failed.
    Failed {
        /// Which: a stage's place, or `None` for a feed.
        stage: Option<usize>,
        /// What it answered.
        error: ProviderError,
        /// Whether trying again could help.
        again: bool,
    },
    /// A drain's reader went away.
    ReaderGone,
}

/// One bounded queue between two threads.
struct Link {
    queue: Mutex<LinkState>,
    producer: Waker,
    consumer: Waker,
}

struct LinkState {
    /// Each unit with the output it came from.
    units: VecDeque<(u32, Unit)>,
    depth: usize,
    ended: bool,
    gap: bool,
    dropped: u64,
}

impl Link {
    fn new(depth: usize, producer: Waker, consumer: Waker) -> Arc<Link> {
        Arc::new(Link {
            queue: Mutex::new(LinkState {
                units: VecDeque::with_capacity(depth.max(1)),
                depth: depth.max(1),
                ended: false,
                gap: false,
                dropped: 0,
            }),
            producer,
            consumer,
        })
    }

    /// Puts `unit` in, or hands it back when full (and not live).
    fn push(&self, output: u32, mut unit: Unit, live: bool) -> Result<(), Unit> {
        let mut state = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        if state.units.len() >= state.depth {
            if !live {
                return Err(unit);
            }
            let oldest = state.units.pop_front();
            state.dropped += 1;
            state.gap = true;
            drop(oldest);
        }
        if core::mem::take(&mut state.gap) {
            unit.set_flags(unit.flags() | flags::GAP);
        }
        state.units.push_back((output, unit));
        drop(state);
        self.consumer.wake();
        Ok(())
    }

    /// Whether a unit would go in without waiting.
    fn has_room(&self, live: bool) -> bool {
        live || {
            let state = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            state.units.len() < state.depth
        }
    }

    /// Takes the oldest unit, with its output; and whether the queue has ended and is empty.
    fn pop(&self) -> (Option<(u32, Unit)>, bool) {
        let mut state = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        let unit = state.units.pop_front();
        let over = state.ended && state.units.is_empty();
        drop(state);
        if unit.is_some() {
            self.producer.wake();
        }
        (unit, over)
    }

    /// Moves units out into `slots`, as many as fit; answers whether the queue has ended and is empty.
    fn pop_into(&self, slots: &mut Slots) -> bool {
        let mut state = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        let mut moved = false;
        while !slots.is_full() {
            let Some((output, unit)) = state.units.pop_front() else {
                break;
            };
            moved = true;
            if let Err(unit) = slots.put(unit) {
                state.units.push_front((output, unit));
                break;
            }
        }
        let over = state.ended && state.units.is_empty();
        drop(state);
        if moved {
            self.producer.wake();
        }
        over
    }

    fn end(&self) {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ended = true;
        self.consumer.wake();
    }

    fn clear(&self) {
        let units: VecDeque<(u32, Unit)> = core::mem::take(
            &mut self
                .queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .units,
        );
        drop(units);
    }
}

/// What every thread of a chain shares.
struct Shared {
    stop: AtomicBool,
    ended: Mutex<Option<Ended>>,
    wakers: Mutex<Vec<Waker>>,
    links: Mutex<Vec<Arc<Link>>>,
}

impl Shared {
    fn end(&self, how: Ended) {
        {
            let mut ended = self.ended.lock().unwrap_or_else(PoisonError::into_inner);
            if ended.is_none() {
                *ended = Some(how);
            }
        }
        self.stop.store(true, Ordering::Release);
        for waker in self
            .wakers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            waker.wake();
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
}

/// A chain to run: stages, feeds and drains, wired by [`Source`]s.
#[derive(Default)]
pub struct Chain {
    feeds: Vec<(Box<dyn Feed>, Waker)>,
    stages: Vec<(Object<dyn Run>, Vec<Source>, Waker)>,
    drains: Vec<(Source, Box<dyn Drain>, u32)>,
    options: Options,
}

impl core::fmt::Debug for Chain {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Chain")
            .field("feeds", &self.feeds.len())
            .field("stages", &self.stages.len())
            .field("drains", &self.drains.len())
            .finish()
    }
}

/// A chain running.
pub struct Running {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl core::fmt::Debug for Running {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Running")
            .field("threads", &self.threads.len())
            .finish()
    }
}

impl Chain {
    /// An empty chain run with `options`.
    pub fn new(options: Options) -> Chain {
        Chain {
            options,
            ..Chain::default()
        }
    }

    /// Adds a feed: what [`Source`]s `{ stage: None, at }` name, `at` being its place among the feeds.
    pub fn feed(&mut self, feed: Box<dyn Feed>) -> u32 {
        self.feeds.push((feed, Waker::new()));
        (self.feeds.len() - 1) as u32
    }

    /// Adds a stage: `run`, opened with `waker`'s [`signal`](Waker::signal), taking each input from where `inputs`
    /// says. Answers its place.
    pub fn stage(&mut self, run: Object<dyn Run>, inputs: Vec<Source>, waker: Waker) -> u32 {
        self.stages.push((run, inputs, waker));
        (self.stages.len() - 1) as u32
    }

    /// Sends what `from` names to `drain`, under `output` (what the drain is told). A stage's outputs that nothing
    /// takes are given back as they come.
    pub fn drain(&mut self, from: Source, drain: Box<dyn Drain>, output: u32) {
        self.drains.push((from, drain, output));
    }

    /// Sends every output of `stage` that no other stage or drain takes to `drain`, under its own number: for a
    /// stage whose outputs are known only while it runs.
    pub fn drain_rest(&mut self, stage: u32, drain: Box<dyn Drain>) {
        self.drains.push((
            Source {
                stage: Some(stage),
                at: u32::MAX,
            },
            drain,
            u32::MAX,
        ));
    }

    /// A chain of `plan`'s stages, each opened on `steps` (by its place in the request's steps), taking the flows
    /// there are from `feeds` (by their place in [`Request::have`](crate::plan::Request::have)). The flows wanted
    /// are at [`Plan::outputs`](crate::plan::Plan::outputs); give each a [`drain`](Chain::drain).
    ///
    /// # Errors
    ///
    /// A step refused to open; what was opened is dropped.
    pub fn of_plan(
        plan: &crate::plan::Plan,
        have: &[crate::model::Described],
        steps: &[&dyn crate::kinds::Step],
        feeds: Vec<Box<dyn Feed>>,
        options: Options,
    ) -> Result<Chain, ProviderError> {
        let mut chain = Chain::new(options);
        for feed in feeds {
            chain.feed(feed);
        }
        for stage in &plan.stages {
            let inputs: Vec<crate::model::Described> = stage
                .inputs
                .iter()
                .map(|source| match source.stage {
                    None => have.get(source.at as usize).cloned().unwrap_or_default(),
                    Some(at) => plan.stages[at as usize].gives[source.at as usize].clone(),
                })
                .collect();
            let step = steps
                .get(stage.step as usize)
                .ok_or_else(|| crate::error::not_found("a stage names a step that is not given"))?;
            let waker = Waker::new();
            let open = crate::model::Open {
                edges: stage.edges.clone(),
                inputs,
                holds: stage.holds.clone(),
                ..crate::model::Open::default()
            };
            let run = step.open(open, waker.signal())?;
            chain.stage(run, stage.inputs.clone(), waker);
        }
        Ok(chain)
    }

    /// Starts every thread.
    ///
    /// # Errors
    ///
    /// A thread could not be started; nothing runs.
    pub fn start(self) -> Result<Running, ProviderError> {
        let options = self.options;
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            ended: Mutex::new(None),
            wakers: Mutex::new(Vec::new()),
            links: Mutex::new(Vec::new()),
        });
        let drain_wakers: Vec<Waker> = self.drains.iter().map(|_| Waker::new()).collect();
        let waker_of = |source: &Source| match source.stage {
            Some(stage) => self.stages[stage as usize].2.clone(),
            None => self.feeds[source.at as usize].1.clone(),
        };
        // Each consumer's link, by the source it takes.
        let mut outgoing: Vec<(Source, Arc<Link>)> = Vec::new();
        let mut stage_inputs: Vec<Vec<Arc<Link>>> = Vec::new();
        for (_, inputs, waker) in &self.stages {
            let mut links = Vec::new();
            for source in inputs {
                let link = Link::new(options.depth, waker_of(source), waker.clone());
                outgoing.push((*source, Arc::clone(&link)));
                links.push(link);
            }
            stage_inputs.push(links);
        }
        let mut drain_links = Vec::new();
        for ((source, _, _), waker) in self.drains.iter().zip(&drain_wakers) {
            let producer = match source.stage {
                Some(stage) => self.stages[stage as usize].2.clone(),
                None => self.feeds[source.at as usize].1.clone(),
            };
            let link = Link::new(options.depth, producer, waker.clone());
            outgoing.push((*source, Arc::clone(&link)));
            drain_links.push(link);
        }
        {
            let mut wakers = shared.wakers.lock().unwrap_or_else(PoisonError::into_inner);
            wakers.extend(self.feeds.iter().map(|(_, waker)| waker.clone()));
            wakers.extend(self.stages.iter().map(|(_, _, waker)| waker.clone()));
            wakers.extend(drain_wakers.iter().cloned());
            let mut links = shared.links.lock().unwrap_or_else(PoisonError::into_inner);
            links.extend(outgoing.iter().map(|(_, link)| Arc::clone(link)));
        }
        let links_from = |stage: Option<u32>, at: u32| -> Vec<Arc<Link>> {
            outgoing
                .iter()
                .filter(|(source, _)| source.stage == stage && source.at == at)
                .map(|(_, link)| Arc::clone(link))
                .collect()
        };

        let mut threads = Vec::new();
        let mut spawn =
            |name: String, work: Box<dyn FnOnce() + Send>| -> Result<(), ProviderError> {
                let handle = std::thread::Builder::new()
                    .name(name)
                    .spawn(work)
                    .map_err(|_| {
                        crate::error::internal("a thread of the chain could not be started")
                    })?;
                threads.push(handle);
                Ok(())
            };
        for (at, (feed, waker)) in self.feeds.into_iter().enumerate() {
            let link = links_from(None, at as u32);
            let shared = Arc::clone(&shared);
            spawn(
                alloc::format!("cibucan feed {at}"),
                Box::new(move || run_feed(feed, waker, link, &shared, options)),
            )?;
        }
        for (at, ((run, _, waker), inputs)) in self.stages.into_iter().zip(stage_inputs).enumerate()
        {
            let rest = outgoing
                .iter()
                .find(|(source, _)| source.stage == Some(at as u32) && source.at == u32::MAX)
                .map(|(_, link)| Arc::clone(link));
            let outputs: Vec<(u32, Arc<Link>)> = outgoing
                .iter()
                .filter(|(source, _)| source.stage == Some(at as u32) && source.at != u32::MAX)
                .map(|(source, link)| (source.at, Arc::clone(link)))
                .collect();
            let shared = Arc::clone(&shared);
            spawn(
                alloc::format!("cibucan stage {at}"),
                Box::new(move || {
                    run_stage(
                        at,
                        RunHandle::new(run),
                        waker,
                        inputs,
                        outputs,
                        rest,
                        &shared,
                        options,
                    );
                }),
            )?;
        }
        for (((_, drain, output), waker), link) in
            self.drains.into_iter().zip(drain_wakers).zip(drain_links)
        {
            let shared = Arc::clone(&shared);
            spawn(
                String::from("cibucan drain"),
                Box::new(move || run_drain(drain, output, waker, link, &shared, options)),
            )?;
        }
        Ok(Running { shared, threads })
    }
}

impl Running {
    /// Ends the chain now: every run is cancelled and every unit given back.
    pub fn cancel(&self) {
        self.shared.end(Ended::Cancelled);
    }

    /// Waits for every thread, and answers how it ended.
    pub fn wait(mut self) -> Ended {
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        for link in self
            .shared
            .links
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            link.clear();
        }
        self.shared
            .ended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .unwrap_or(Ended::Finished)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if !self.threads.is_empty() {
            self.shared.end(Ended::Cancelled);
            for thread in self.threads.drain(..) {
                let _ = thread.join();
            }
        }
        for link in self
            .shared
            .links
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            link.clear();
        }
    }
}

fn failed(stage: Option<usize>, error: ProviderError) -> Ended {
    let again = crate::error::may_help_again(&error);
    Ended::Failed {
        stage,
        error,
        again,
    }
}

fn run_feed(
    mut feed: Box<dyn Feed>,
    waker: Waker,
    links: Vec<Arc<Link>>,
    shared: &Shared,
    options: Options,
) {
    let mut slots = Slots::new(options.batch);
    let mut more = true;
    while !shared.stopped() {
        let seen = waker.generation();
        let mut moved = false;
        if more && slots.is_empty() {
            match feed.feed(&mut slots, &waker) {
                Ok(still) => more = still,
                Err(error) => {
                    shared.end(failed(None, error));
                    break;
                }
            }
        }
        let handed = (|| -> Result<(), ProviderError> {
            while let Some(unit) = slots.take() {
                if links.is_empty() {
                    drop(unit);
                    continue;
                }
                match push_all(links.iter(), 0, unit, options.live)? {
                    None => moved = true,
                    Some(unit) => {
                        let _ = slots.put(unit);
                        break;
                    }
                }
            }
            Ok(())
        })();
        if let Err(error) = handed {
            shared.end(failed(None, error));
            break;
        }
        if !more && slots.is_empty() {
            for link in &links {
                link.end();
            }
            break;
        }
        if !moved {
            waker.wait(seen);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_stage(
    at: usize,
    mut run: RunHandle,
    waker: Waker,
    inputs: Vec<Arc<Link>>,
    outputs: Vec<(u32, Arc<Link>)>,
    rest: Option<Arc<Link>>,
    shared: &Shared,
    options: Options,
) {
    let mut pending: Vec<Slots> = inputs.iter().map(|_| Slots::new(options.batch)).collect();
    let mut input_ended: Vec<bool> = alloc::vec![false; inputs.len()];
    let mut out_slots = Slots::new(options.batch);
    // Outputs by number: ended, and what waits for room downstream.
    let mut ended: Vec<bool> = Vec::with_capacity(64);
    // The output whose units in `out_slots` wait for room downstream: they stay there, so nothing is allocated.
    let mut held: Option<u32> = None;
    let mut count = 0u32;
    let outcome: Result<bool, ProviderError> = (|| {
        while !shared.stopped() {
            let seen = waker.generation();
            let mut moved = false;
            for (index, link) in inputs.iter().enumerate() {
                let slots = &mut pending[index];
                let over = if slots.is_empty() {
                    link.pop_into(slots)
                } else {
                    false
                };
                if !slots.is_empty() {
                    let answer = run.offer(index as u32, slots)?;
                    moved |= answer.count > 0;
                } else if over && !input_ended[index] {
                    run.end(index as u32)?;
                    input_ended[index] = true;
                    moved = true;
                }
            }
            // What waited for room goes first.
            if let Some(output) = held {
                moved |= deliver(output, &mut out_slots, &outputs, rest.as_ref(), options)?;
                if out_slots.is_empty() {
                    held = None;
                }
            }
            if held.is_none() {
                let now = run.outputs()?;
                if now > count {
                    count = now;
                    while ended.len() < count as usize {
                        ended.push(false);
                    }
                }
                for output in 0..count {
                    if ended[output as usize] {
                        continue;
                    }
                    let answer = run.pull(output, &mut out_slots)?;
                    if answer.count > 0 {
                        moved = true;
                        deliver(output, &mut out_slots, &outputs, rest.as_ref(), options)?;
                    }
                    if answer.ended {
                        ended[output as usize] = true;
                        moved = true;
                    }
                    if !out_slots.is_empty() {
                        held = Some(output);
                        break;
                    }
                }
            }
            if held.is_none() && count > 0 && ended.iter().all(|over| *over) {
                for (_, link) in &outputs {
                    link.end();
                }
                if let Some(rest) = &rest {
                    rest.end();
                }
                return Ok(true);
            }
            if !moved {
                waker.wait(seen);
            }
        }
        Ok(false)
    })();
    if let Err(error) = outcome {
        shared.end(failed(Some(at), error));
    }
    if shared.stopped() {
        let _ = run.cancel();
    }
    drop(pending);
    drop(out_slots);
    drop(run);
}

/// Hands the units of `slots` to the links of `output` (every one of them: a tee), as many as there is room for.
/// Answers whether any moved.
fn deliver(
    output: u32,
    slots: &mut Slots,
    outputs: &[(u32, Arc<Link>)],
    rest: Option<&Arc<Link>>,
    options: Options,
) -> Result<bool, ProviderError> {
    let named = outputs.iter().any(|(at, _)| *at == output);
    let mut moved = false;
    while let Some(unit) = slots.take() {
        let left = if named {
            let links = outputs
                .iter()
                .filter(|(at, _)| *at == output)
                .map(|(_, link)| link);
            push_all(links, output, unit, options.live)?
        } else if let Some(rest) = rest {
            rest.push(output, unit, options.live).err()
        } else {
            drop(unit);
            None
        };
        match left {
            None => moved = true,
            Some(unit) => {
                let _ = slots.put(unit);
                break;
            }
        }
    }
    Ok(moved)
}

/// Puts `unit` in every link of `links`: the unit itself in the first, and a share of it (or a copy) in each other.
/// Hands it back untouched when one of them has no room; only this thread puts into them, so room seen stays.
///
/// # Errors
///
/// Bad value: the unit must go to several and can be neither shared nor copied.
fn push_all<'a>(
    links: impl Iterator<Item = &'a Arc<Link>> + Clone,
    output: u32,
    mut unit: Unit,
    live: bool,
) -> Result<Option<Unit>, ProviderError> {
    if !links.clone().all(|link| link.has_room(live)) {
        return Ok(Some(unit));
    }
    let mut links = links;
    let Some(first) = links.next() else {
        drop(unit);
        return Ok(None);
    };
    for link in links {
        let another = match unit.share() {
            Some(another) => another,
            None => unit.copy().ok_or_else(|| {
                crate::error::bad_value(
                    "a unit fed to several steps can be neither shared by its owner nor copied",
                )
            })?,
        };
        if let Err(back) = link.push(output, another, live) {
            drop(back);
        }
    }
    Ok(first.push(output, unit, live).err())
}

fn run_drain(
    mut drain: Box<dyn Drain>,
    output: u32,
    waker: Waker,
    link: Arc<Link>,
    shared: &Shared,
    options: Options,
) {
    let _ = options;
    while !shared.stopped() {
        let seen = waker.generation();
        let (unit, over) = link.pop();
        if let Some((from, unit)) = unit {
            let named = if output == u32::MAX { from } else { output };
            if drain.take(named, unit).is_err() {
                shared.end(Ended::ReaderGone);
                return;
            }
            continue;
        }
        if over {
            drain.end(output);
            break;
        }
        waker.wait(seen);
    }
}
