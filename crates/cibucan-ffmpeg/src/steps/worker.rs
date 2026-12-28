//! A whole chain of FFmpeg's steps in the worker program: the host's run writes the container's bytes to the
//! worker's standard input and reads the made container's bytes from its standard output, and nothing else crosses.
//! The worker runs the chain as one [`Pipeline`] on the core's runner. Both sides wait on their own primitives,
//! woken when bytes or room come. One thread of the host's watches the worker: one that stopped answering (a device's
//! encoder that blocks) is ended, and the run fails in words. A worker has stopped answering when, while its output
//! is being read, it neither takes the input offered to it nor gives output for [`QUIET`], or gives nothing for that
//! time after its input ended; the time begins anew whenever it takes input or gives output, so a source that pauses
//! is not a worker that stopped. The kit's `Fallback` counts a conversion's quiet time the same way.

use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::time::Duration;
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Instant;

use cibucan::guatiao::library::ProviderError;
use cibucan::guatiao::{FromValue, Map, Value};
use cibucan::kinds::{moved, readiness};
use cibucan::model::{Described, Limit, Open, Progress};
use cibucan::run::{Chain, Drain, Ended, Feed, Gone, Options, Waker};
use cibucan::unit::{Batch, Pool, Slots, Unit};
use cibucan::{Flow, Source, into_run};

use super::{DEVICE_OPTION, Library, Pipeline};
use crate::hardware::Hardware;

/// The first word of the worker's arguments for a chain of steps.
pub const WORDS: &str = "steps";

/// What the worker says last on standard error when its chain finished, before the number of bytes it wrote: the
/// host knows its output whole when it read them all, whether or not the process then ends.
pub const FINISHED: &str = "the chain finished, bytes written:";

/// The bytes of one unit read from the worker.
const UNIT_BYTES: usize = 256 * 1024;
/// Units waiting each way.
const ROOM: usize = 16;

/// How long a worker may neither take the input offered to it nor give output, or give nothing after its input
/// ended, while its output is read, before it is ended.
pub const QUIET: Duration = Duration::from_secs(30);

/// The worker's words for `open`: `steps <edge>... -- <hold>... -- <option>...`, a hold `property:compare:value`
/// and an option `name=value`.
pub fn words_of(open: &Open) -> Vec<String> {
    let mut words = alloc::vec![WORDS.to_string()];
    words.extend(open.edges.iter().cloned());
    words.push("--".to_string());
    for limit in open.holds.iter().flatten() {
        words.push(format!(
            "{}:{}:{}",
            limit.property,
            limit.compare,
            text_of(&limit.value)
        ));
    }
    words.push("--".to_string());
    for entry in open.options.iter() {
        words.push(format!("{}={}", entry.key(), text_of(entry.value())));
    }
    words
}

fn text_of(value: &Value) -> String {
    if let Ok(number) = u64::from_value(value) {
        return number.to_string();
    }
    if let Ok(flag) = bool::from_value(value) {
        return flag.to_string();
    }
    String::from_value(value).unwrap_or_default()
}

fn value_of(text: &str) -> Value {
    if let Ok(number) = text.parse::<u64>() {
        return Value::from(number);
    }
    match text {
        "true" => Value::from(true),
        "false" => Value::from(false),
        _ => Value::from(text),
    }
}

/// The run the worker's words describe.
fn open_of(words: &[String]) -> Result<Open, String> {
    let mut sections = words.split(|word| word == "--");
    let edges: Vec<String> = sections.next().unwrap_or_default().to_vec();
    let mut holds = Vec::new();
    for hold in sections.next().unwrap_or_default() {
        let mut pieces = hold.splitn(3, ':');
        let (Some(property), Some(compare), Some(value)) =
            (pieces.next(), pieces.next(), pieces.next())
        else {
            return Err(format!("a hold is `property:compare:value`, not `{hold}`"));
        };
        holds.push(Limit::new(property, compare, value_of(value)));
    }
    let mut options = Map::new();
    for option in sections.next().unwrap_or_default() {
        let (name, value) = option
            .split_once('=')
            .ok_or_else(|| format!("an option is `name=value`, not `{option}`"))?;
        options.set(name, value_of(value));
    }
    if edges.first().map(String::as_str) != Some("split")
        || !edges.last().is_some_and(|last| last.starts_with("join"))
    {
        return Err("the worker runs a whole chain, from a container to a container".to_string());
    }
    Ok(Open {
        edges,
        inputs: alloc::vec![Described::new(cibucan::BYTES)],
        holds: alloc::vec![holds],
        options,
        ..Open::default()
    })
}

/// Standard input, as units.
struct Stdin {
    /// Made on the first call, to wake the feed's own thread when a unit comes back.
    pool: Option<Pool>,
    input: std::io::Stdin,
}

impl Feed for Stdin {
    fn feed(&mut self, out: &mut Slots, waker: &Waker) -> Result<bool, ProviderError> {
        let pool = self.pool.get_or_insert_with(|| {
            let waker = waker.clone();
            Pool::with_return(ROOM, UNIT_BYTES, Arc::new(move || waker.wake()))
        });
        let Some(mut unit) = pool.take() else {
            return Ok(true);
        };
        let read = match unit.bytes_mut(0) {
            Some(bytes) => self.input.lock().read(bytes),
            None => Ok(0),
        }
        .map_err(|why| cibucan::error::gone(&format!("standard input: {why}")))?;
        if read == 0 {
            return Ok(false);
        }
        unit.set_len(0, read as u64);
        let _ = out.put(unit);
        Ok(true)
    }
}

/// Standard output, from units, and how many bytes were written to it.
struct Stdout(std::io::Stdout, Arc<core::sync::atomic::AtomicU64>);

impl Drain for Stdout {
    fn take(&mut self, _output: u32, unit: Unit) -> Result<(), Gone> {
        let bytes = unit.bytes(0).unwrap_or(&[]);
        self.0.lock().write_all(bytes).map_err(|_| Gone)?;
        self.1
            .fetch_add(bytes.len() as u64, core::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    fn end(&mut self, _output: u32) {
        let _ = self.0.lock().flush();
    }
}

/// What the worker program does with words that begin with [`WORDS`]: the chain, from standard input to standard
/// output. Why it could not is said on standard error, last; when it finished, [`FINISHED`] and the bytes written.
pub fn work_steps(words: &[String]) -> std::process::ExitCode {
    let written = Arc::new(core::sync::atomic::AtomicU64::new(0));
    let went = (|| -> Result<(), String> {
        let open = open_of(words.get(1..).unwrap_or_default())?;
        let named = open
            .options
            .get(DEVICE_OPTION)
            .and_then(|value| String::from_value(value).ok())
            .and_then(|id| Hardware::of(&id));
        let library = Library::for_edges_on(&open.edges, named)?;
        let waker = Waker::new();
        let wake = {
            let waker = waker.clone();
            Arc::new(move || waker.wake())
        };
        let pipeline =
            Pipeline::open(&library, &open, wake).map_err(|why| why.message().to_string())?;
        let mut chain = Chain::new(Options::default());
        let fed = chain.feed(Box::new(Stdin {
            pool: None,
            input: std::io::stdin(),
        }));
        let stage = chain.stage(
            into_run(pipeline),
            alloc::vec![Source {
                stage: None,
                at: fed,
            }],
            waker,
        );
        chain.drain(
            Source {
                stage: Some(stage),
                at: 0,
            },
            Box::new(Stdout(std::io::stdout(), Arc::clone(&written))),
            0,
        );
        match chain
            .start()
            .map_err(|why| why.message().to_string())?
            .wait()
        {
            Ended::Finished => Ok(()),
            Ended::Failed { error, .. } => Err(error.message().to_string()),
            other => Err(format!("{other:?}")),
        }
    })();
    match went {
        Ok(()) => {
            let _ = std::io::stdout().lock().flush();
            let written = written.load(core::sync::atomic::Ordering::Relaxed);
            eprintln!("{FINISHED} {written}");
            std::process::ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("{why}");
            std::process::ExitCode::FAILURE
        }
    }
}

struct State {
    input: VecDeque<Unit>,
    input_ended: bool,
    /// The writer holds a unit it is writing to the worker.
    writing: bool,
    /// Since when the worker neither took the input offered to it nor gave output, or gave nothing after its input
    /// ended, while its output was read.
    quiet_since: Option<Instant>,
    quiet: Duration,
    output: VecDeque<Unit>,
    output_ended: bool,
    /// Bytes read from the worker, and the bytes it said it wrote when its chain finished.
    read: u64,
    whole: Option<u64>,
    /// Its standard error closed: the process is ending.
    exiting: bool,
    /// The process is over, and whether it ended well: finished, or its output whole.
    reaped: Option<bool>,
    failed: Option<String>,
    cancelled: bool,
    taken: u64,
    given: u64,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    wake: Arc<dyn Fn() + Send + Sync>,
    child: Mutex<Child>,
}

impl Shared {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A whole chain run by the worker program, as a run of the host's.
pub struct WorkerFlow {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
    description: Map,
}

impl core::fmt::Debug for WorkerFlow {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("WorkerFlow").finish_non_exhaustive()
    }
}

impl WorkerFlow {
    /// Starts `program` for `open`, a whole chain from a container to a container.
    ///
    /// # Errors
    ///
    /// The program could not be started.
    pub fn start(
        program: &std::path::Path,
        open: &Open,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<WorkerFlow, ProviderError> {
        let mut child = Command::new(program)
            .args(words_of(open))
            .env("SVT_LOG", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|why| {
                cibucan::error::not_found(&format!("the worker did not start: {why}"))
            })?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| cibucan::error::internal("no stdin"))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| cibucan::error::internal("no stdout"))?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| cibucan::error::internal("no stderr"))?;
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                input: VecDeque::with_capacity(ROOM),
                input_ended: false,
                writing: false,
                quiet_since: None,
                quiet: QUIET,
                output: VecDeque::with_capacity(ROOM),
                output_ended: false,
                read: 0,
                whole: None,
                exiting: false,
                reaped: None,
                failed: None,
                cancelled: false,
                taken: 0,
                given: 0,
            }),
            changed: Condvar::new(),
            wake,
            child: Mutex::new(child),
        });
        let writing = Arc::clone(&shared);
        let writer = std::thread::Builder::new()
            .name("cibucan FFmpeg worker input".to_string())
            .spawn(move || {
                loop {
                    let unit = {
                        let mut state = writing.state();
                        loop {
                            if state.cancelled {
                                return;
                            }
                            if let Some(unit) = state.input.pop_front() {
                                state.writing = true;
                                break Some(unit);
                            }
                            if state.input_ended {
                                break None;
                            }
                            state = writing
                                .changed
                                .wait(state)
                                .unwrap_or_else(PoisonError::into_inner);
                        }
                    };
                    (writing.wake)();
                    let _doing = super::watch::doing(|| "worker: writing its input".to_string());
                    match unit {
                        Some(unit) => {
                            let written = stdin.write_all(unit.bytes(0).unwrap_or(&[]));
                            {
                                // It took input: its quiet time begins anew.
                                let mut state = writing.state();
                                state.writing = false;
                                state.quiet_since = None;
                            }
                            writing.changed.notify_all();
                            if written.is_err() {
                                return;
                            }
                        }
                        None => return,
                    }
                }
            })
            .map_err(|_| cibucan::error::internal("a thread could not be started"))?;
        let reading = Arc::clone(&shared);
        let reader = std::thread::Builder::new()
            .name("cibucan FFmpeg worker output".to_string())
            .spawn(move || {
                let returned = Arc::clone(&reading);
                let pool = Pool::with_return(
                    ROOM + 2,
                    UNIT_BYTES,
                    // Under the lock, so the reader cannot miss it between looking and waiting; nothing here
                    // lets a unit go while holding it.
                    Arc::new(move || {
                        let _held = returned.state();
                        returned.changed.notify_all();
                    }),
                );
                loop {
                    let mut unit = {
                        let mut state = reading.state();
                        loop {
                            if state.cancelled {
                                return;
                            }
                            if state.output.len() < ROOM
                                && let Some(unit) = pool.take()
                            {
                                break unit;
                            }
                            state = reading
                                .changed
                                .wait(state)
                                .unwrap_or_else(PoisonError::into_inner);
                        }
                    };
                    let doing = super::watch::doing(|| "worker: reading its output".to_string());
                    let read = unit.bytes_mut(0).map_or(Ok(0), |bytes| stdout.read(bytes));
                    drop(doing);
                    let mut state = reading.state();
                    match read {
                        Ok(0) | Err(_) => {
                            state.output_ended = true;
                            drop(state);
                            (reading.wake)();
                            return;
                        }
                        Ok(count) => {
                            unit.set_len(0, count as u64);
                            state.output.push_back(unit);
                            state.quiet_since = None;
                            state.read += count as u64;
                            if state.whole.is_some_and(|whole| state.read >= whole) {
                                // All it said it wrote: what follows, if anything, is not waited for.
                                state.output_ended = true;
                                drop(state);
                                reading.changed.notify_all();
                                (reading.wake)();
                                return;
                            }
                        }
                    }
                    drop(state);
                    reading.changed.notify_all();
                    (reading.wake)();
                }
            })
            .map_err(|_| cibucan::error::internal("a thread could not be started"))?;
        let telling = Arc::clone(&shared);
        let teller = std::thread::Builder::new()
            .name("cibucan FFmpeg worker errors".to_string())
            .spawn(move || {
                let mut last = None;
                cibucan_kit::each_line(&mut stderr, |line| {
                    let line = line.trim();
                    if let Some(bytes) = line.strip_prefix(FINISHED) {
                        let mut state = telling.state();
                        state.whole = bytes.trim().parse().ok();
                        if state.whole.is_some_and(|whole| state.read >= whole) {
                            state.output_ended = true;
                        }
                        drop(state);
                        telling.changed.notify_all();
                        (telling.wake)();
                    } else if !line.is_empty() {
                        last = Some(line.to_string());
                    }
                });
                let mut state = telling.state();
                state.exiting = true;
                if state.whole.is_none()
                    && let Some(last) = last
                {
                    state.failed.get_or_insert(last);
                }
                drop(state);
                telling.changed.notify_all();
                (telling.wake)();
            })
            .map_err(|_| cibucan::error::internal("a thread could not be started"))?;
        let watching = Arc::clone(&shared);
        let watcher = std::thread::Builder::new()
            .name("cibucan FFmpeg worker watch".to_string())
            .spawn(move || watch(&watching))
            .map_err(|_| cibucan::error::internal("a thread could not be started"))?;
        let mut description = Map::new();
        let essence = open
            .edges
            .last()
            .and_then(|last| last.split_once('.'))
            .map(|(_, essence)| essence.to_string())
            .unwrap_or_default();
        description.set(cibucan::model::bytes::TYPE, essence.as_str());
        Ok(WorkerFlow {
            shared,
            threads: alloc::vec![writer, reader, teller, watcher],
            description,
        })
    }
}

/// Ends the worker once it stopped answering for its quiet time: offered input it does not take, or its input ended,
/// and nothing given, while its output is being read. Waits on the state's condition, woken by every change, and for
/// no longer than the time left.
fn watch(shared: &Shared) {
    let mut state = shared.state();
    loop {
        if state.cancelled {
            return;
        }
        if state.output_ended {
            drop(state);
            reap(shared);
            return;
        }
        // Given input, or all of it: what it has is enough to answer with something.
        let pressed = (!state.input.is_empty() || state.writing || state.input_ended)
            && state.output.len() < ROOM;
        if !pressed {
            state.quiet_since = None;
            state = shared
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
            continue;
        }
        let since = *state.quiet_since.get_or_insert_with(Instant::now);
        let left = state.quiet.saturating_sub(since.elapsed());
        if left.is_zero() {
            let quiet = state.quiet.as_secs();
            state.failed = Some(if state.input_ended {
                format!(
                    "the worker gave nothing for {quiet} s after its input ended, and was ended"
                )
            } else {
                format!(
                    "the worker neither took the input offered to it nor gave anything for {quiet} s, and was ended"
                )
            });
            drop(state);
            let _ = shared
                .child
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .kill();
            (shared.wake)();
            // Ended: what is left is to wait for it, as for any worker whose output ended.
            reap(shared);
            return;
        }
        state = shared
            .changed
            .wait_timeout(state, left)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
}

/// Waits, once its output ended, for the worker to end: for no longer than its quiet time, after which it is ended.
/// Output it said whole and gave is no failure, however the process ends.
fn reap(shared: &Shared) {
    let mut state = shared.state();
    let deadline = Instant::now() + state.quiet;
    while !state.exiting && !state.cancelled {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        state = shared
            .changed
            .wait_timeout(state, left)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
    let exiting = state.exiting;
    drop(state);
    let ended_well = {
        let mut child = shared.child.lock().unwrap_or_else(PoisonError::into_inner);
        // Its standard error closed as it ends; one still running past its time is ended.
        if !exiting {
            let _ = child.kill();
        }
        child.wait().is_ok_and(|status| status.success())
    };
    let mut state = shared.state();
    let whole = state.whole.is_some_and(|whole| state.read >= whole);
    state.reaped = Some(whole || (ended_well && state.failed.is_none()));
    drop(state);
    shared.changed.notify_all();
    (shared.wake)();
}

impl WorkerFlow {
    /// The worker's process id, for a host that measures it.
    pub fn id(&self) -> u32 {
        self.shared
            .child
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .id()
    }

    /// Ends the worker once it stopped answering for `quiet`, in place of [`QUIET`].
    #[must_use]
    pub fn quiet_for(self, quiet: Duration) -> WorkerFlow {
        self.shared.state().quiet = quiet;
        self.shared.changed.notify_all();
        self
    }
}

impl Flow for WorkerFlow {
    fn poll(&mut self) -> u32 {
        let state = self.shared.state();
        let mut bits = 0;
        let over = state.output_ended && state.reaped.is_some();
        if !state.output.is_empty() || over {
            bits |= readiness::OUTPUT;
        }
        if state.input.len() < ROOM && !state.input_ended {
            bits |= readiness::ROOM;
        }
        if over && state.output.is_empty() {
            bits |= readiness::ENDED;
        }
        bits
    }

    fn offer(&mut self, _input: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError> {
        let mut state = self.shared.state();
        let mut count = 0;
        for at in 0..units.capacity() {
            if state.input.len() >= ROOM {
                break;
            }
            let Some(unit) = units.take(at) else {
                continue;
            };
            state.input.push_back(unit);
            count += 1;
        }
        state.taken += count;
        let full = if state.input.len() >= ROOM {
            moved::FULL
        } else {
            0
        };
        drop(state);
        self.shared.changed.notify_all();
        Ok(count | full)
    }

    fn pull(&mut self, _output: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError> {
        let mut state = self.shared.state();
        let mut count = 0;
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
        // Over once its output ended and the process was waited for, which takes no longer than its quiet time.
        let ended = state.output_ended && state.output.is_empty();
        let reaped = state.reaped.filter(|_| ended);
        let failed = state.failed.clone();
        drop(state);
        self.shared.changed.notify_all();
        match reaped {
            Some(true) => Ok(count | moved::ENDED),
            Some(false) => Err(cibucan::error::bad_value(
                &failed.unwrap_or_else(|| "the worker failed".to_string()),
            )),
            None => Ok(count),
        }
    }

    fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
        self.shared.state().input_ended = true;
        self.shared.changed.notify_all();
        Ok(())
    }

    fn outputs(&mut self) -> u32 {
        1
    }

    fn describe(&mut self, _output: u32) -> Result<Map, ProviderError> {
        Ok(self.description.clone())
    }

    fn progress(&mut self) -> Progress {
        let state = self.shared.state();
        Progress {
            taken: state.taken,
            given: state.given,
            ..Progress::default()
        }
    }

    fn cancel(&mut self) {
        let mut state = self.shared.state();
        state.cancelled = true;
        let input = core::mem::take(&mut state.input);
        let output = core::mem::take(&mut state.output);
        drop(state);
        drop((input, output));
        self.shared.changed.notify_all();
        let _ = self
            .shared
            .child
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .kill();
    }
}

impl Drop for WorkerFlow {
    fn drop(&mut self) {
        self.cancel();
        let _ = self
            .shared
            .child
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .wait();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}
