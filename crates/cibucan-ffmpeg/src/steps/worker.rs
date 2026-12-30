//! A chain of FFmpeg's steps in the worker program: the host's run writes the container's bytes to the worker's
//! standard input and reads what was made from its standard output, the made container's bytes for a whole chain and
//! frames (`frames`) for `split` to `cues`. The worker runs the chain as one [`Pipeline`] on the core's runner. Both
//! sides wait on their own primitives, woken when bytes or room come. One thread of the host's watches the worker:
//! one that stopped answering (a device's encoder that blocks) is ended, and the run fails in words. A worker has
//! stopped answering when, while its output is being read, it neither takes the input offered to it nor gives output
//! for [`QUIET`], or gives nothing for that time after its input ended; the time begins anew whenever it takes input
//! or gives output, so a source that pauses is not a worker that stopped. The kit's `Fallback` counts a conversion's
//! quiet time the same way.

use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::time::Duration;
use std::io::{Read, Write};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Instant;

use cibucan::guatiao::library::ProviderError;
use cibucan::guatiao::{FromValue, Map, Status, Value};
use cibucan::kinds::{moved, readiness};
use cibucan::model::{Ask, Described, Limit, Open, Progress};
use cibucan::run::{Chain, Drain, Ended, Feed, Gone, Options, Waker};
use cibucan::unit::{Batch, Pool, Slots, Unit};
use cibucan::{Flow, Source, into_run};

use super::frames::{self, Frame};
use super::{DEVICE_OPTION, Library, Pipeline};
use crate::hardware::Hardware;

/// The first word of the worker's arguments for a chain of steps.
pub const WORDS: &str = "steps";

/// What the worker says last on standard error when its chain finished, before the number of bytes it wrote: the
/// host knows its output whole when it read them all, whether or not the process then ends.
pub const FINISHED: &str = "the chain finished, bytes written:";

/// What the worker says last on standard error when its chain failed, before the error's status as a number, `: ` and
/// why: the host answers with that status. A worker that ends without a word of either kind failed itself.
pub const FAILED: &str = "the chain failed, status";

/// The error a line of [`FAILED`] says.
fn failure_said(line: &str) -> Option<ProviderError> {
    let (status, why) = line.strip_prefix(FAILED)?.split_once(": ")?;
    match Status::from(status.trim().parse::<u32>().ok()?) {
        Status::GUATIAO_OK => None,
        status => Some(ProviderError::new(status, why)),
    }
}

/// The bytes of one unit read from the worker.
const UNIT_BYTES: usize = 256 * 1024;
/// Units waiting each way.
const ROOM: usize = 16;
/// The bytes of screens waiting for the host past which no more are read: a screen of pictures may be tens of MiB.
const HELD: usize = 64 * 1024 * 1024;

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
    let open = Open {
        edges,
        inputs: alloc::vec![Described::new(cibucan::BYTES)],
        holds: alloc::vec![holds],
        options,
        ..Open::default()
    };
    if !super::whole(&open) && !super::cued(&open) {
        return Err(
            "the worker runs a whole chain, from a container to a container or a still, or `split` to `cues`"
                .to_string(),
        );
    }
    Ok(open)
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

/// Why a run that answers frames failed, once it has.
type Failure = Arc<Mutex<Option<ProviderError>>>;

fn failure_of(failure: &Failure) -> std::sync::MutexGuard<'_, Option<ProviderError>> {
    failure.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A pipeline whose failure is kept and answered to the runner as the end of its output: the runner drops what waits
/// for the drain when a stage fails, and what was made before the failure is the host's.
struct Ending {
    run: Pipeline,
    failure: Failure,
    over: bool,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Ending {
    fn fail(&mut self, error: ProviderError) {
        self.over = true;
        failure_of(&self.failure).get_or_insert(error);
        (self.wake)();
    }
}

impl Flow for Ending {
    fn poll(&mut self) -> u32 {
        if self.over {
            readiness::OUTPUT | readiness::ENDED
        } else {
            self.run.poll()
        }
    }

    fn offer(&mut self, input: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError> {
        if !self.over {
            match self.run.offer(input, units) {
                Ok(answer) => return Ok(answer),
                Err(error) => self.fail(error),
            }
        }
        // Nothing reads what still comes.
        let mut count = 0;
        for at in 0..units.capacity() {
            count += u64::from(units.take(at).is_some());
        }
        Ok(count)
    }

    fn pull(&mut self, output: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError> {
        if !self.over {
            match self.run.pull(output, units) {
                Ok(answer) => return Ok(answer),
                Err(error) => self.fail(error),
            }
        }
        // What it put there before it failed is handed on.
        let filled = (0..units.capacity())
            .filter(|at| units.is_filled(*at))
            .count();
        Ok(filled as u64 | moved::ENDED)
    }

    fn end(&mut self, input: u32) -> Result<(), ProviderError> {
        if !self.over
            && let Err(error) = self.run.end(input)
        {
            self.fail(error);
        }
        Ok(())
    }

    fn outputs(&mut self) -> u32 {
        self.run.outputs().max(1)
    }

    fn describe(&mut self, output: u32) -> Result<Map, ProviderError> {
        self.run.describe(output)
    }

    fn asking(&mut self) -> Vec<Ask> {
        self.run.asking()
    }

    fn progress(&mut self) -> Progress {
        self.run.progress()
    }

    fn cancel(&mut self) {
        self.run.cancel();
    }
}

/// Standard output, as frames: each description and screen as it comes, and last why the run failed, if it did.
struct Frames {
    output: std::io::Stdout,
    written: Arc<core::sync::atomic::AtomicU64>,
    failure: Failure,
}

impl Frames {
    fn put(&self, kind: u8, body: Result<Vec<u8>, ProviderError>) -> Result<(), Gone> {
        let error = match body {
            Ok(body) => match frames::write(&mut self.output.lock(), kind, &body) {
                Ok(bytes) => {
                    self.written
                        .fetch_add(bytes, core::sync::atomic::Ordering::Relaxed);
                    return Ok(());
                }
                Err(why) if why.kind() == std::io::ErrorKind::InvalidData => {
                    cibucan::error::internal("a frame too large to hand over")
                }
                Err(_) => return Err(Gone),
            },
            Err(error) => error,
        };
        self.fail(&error);
        *failure_of(&self.failure) = Some(error);
        Err(Gone)
    }

    /// Says why, in the frame the host reads it from.
    fn fail(&self, error: &ProviderError) {
        let body = frames::failure_body(error);
        let _ = frames::write(&mut self.output.lock(), frames::FAILURE, &body);
    }
}

impl Drain for Frames {
    fn take(&mut self, _output: u32, unit: Unit) -> Result<(), Gone> {
        self.put(frames::UNIT, frames::unit_body(&unit))
    }

    fn described(&mut self, _output: u32, description: &Map) {
        // A host that is gone is found by the next write.
        let _ = self.put(frames::DESCRIPTION, frames::description_body(description));
    }

    fn end(&mut self, _output: u32) {
        let failure = failure_of(&self.failure);
        if let Some(error) = failure.as_ref() {
            self.fail(error);
        }
    }
}

/// What the worker program does with words that begin with [`WORDS`]: the chain, from standard input to standard
/// output. Why it could not is said on standard error, last, after [`FAILED`], and for `split` to `cues` in a failure's
/// frame as well; when it finished, [`FINISHED`] and the bytes written.
pub fn work_steps(words: &[String]) -> std::process::ExitCode {
    let written = Arc::new(core::sync::atomic::AtomicU64::new(0));
    let failure = Failure::default();
    let mut framed = false;
    let went = (|| -> Result<(), ProviderError> {
        let open = open_of(words.get(1..).unwrap_or_default())
            .map_err(|why| cibucan::error::bad_value(&why))?;
        framed = super::cued(&open);
        let named = open
            .options
            .get(DEVICE_OPTION)
            .and_then(|value| String::from_value(value).ok())
            .and_then(|id| Hardware::of(&id));
        let library = Library::for_edges_on(&open.edges, named)
            .map_err(|why| cibucan::error::not_found(&why))?;
        let waker = Waker::new();
        let wake: Arc<dyn Fn() + Send + Sync> = {
            let waker = waker.clone();
            Arc::new(move || waker.wake())
        };
        let pipeline = Pipeline::open(&library, &open, Arc::clone(&wake))?;
        let (run, drain): (_, Box<dyn Drain>) = if framed {
            let ending = Ending {
                run: pipeline,
                failure: Arc::clone(&failure),
                over: false,
                wake,
            };
            let drain = Frames {
                output: std::io::stdout(),
                written: Arc::clone(&written),
                failure: Arc::clone(&failure),
            };
            (into_run(ending), Box::new(drain))
        } else {
            let drain = Stdout(std::io::stdout(), Arc::clone(&written));
            (into_run(pipeline), Box::new(drain))
        };
        let mut chain = Chain::new(Options::default());
        let fed = chain.feed(Box::new(Stdin {
            pool: None,
            input: std::io::stdin(),
        }));
        let stage = chain.stage(
            run,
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
            drain,
            0,
        );
        match chain.start()?.wait() {
            Ended::Finished => Ok(()),
            Ended::Failed { error, .. } => Err(error),
            other => Err(cibucan::error::internal(&format!("{other:?}"))),
        }
    })();
    // A failure the drain was told of has its frame already.
    let said = failure_of(&failure).take();
    let went = match said {
        Some(error) => Err(error),
        None => went.inspect_err(|error| {
            if framed {
                let body = frames::failure_body(error);
                let _ = frames::write(&mut std::io::stdout().lock(), frames::FAILURE, &body);
            }
        }),
    };
    match went {
        Ok(()) => {
            let _ = std::io::stdout().lock().flush();
            let written = written.load(core::sync::atomic::Ordering::Relaxed);
            eprintln!("{FINISHED} {written}");
            std::process::ExitCode::SUCCESS
        }
        Err(why) => {
            // One line, whatever the message holds.
            let said = why.message().replace(['\r', '\n'], " ");
            eprintln!("{FAILED} {}: {said}", u32::from(why.status));
            std::process::ExitCode::FAILURE
        }
    }
}

/// What waits for the host, in the order the worker gave it.
#[expect(
    clippy::large_enum_variant,
    reason = "a unit is the common item; boxing it would allocate per unit"
)]
enum Item {
    Unit(Unit),
    /// The description of the units after it.
    Said(Map),
}

struct State {
    /// The worker answers in frames, for `split` to `cues`, else in the made container's bytes.
    framed: bool,
    input: VecDeque<Unit>,
    input_ended: bool,
    /// The writer holds a unit it is writing to the worker.
    writing: bool,
    /// Since when the worker neither took the input offered to it nor gave output, or gave nothing after its input
    /// ended, while its output was read.
    quiet_since: Option<Instant>,
    quiet: Duration,
    output: VecDeque<Item>,
    /// The bytes of the screens in `output`.
    held: usize,
    output_ended: bool,
    /// Bytes read from the worker, and the bytes it said it wrote when its chain finished.
    read: u64,
    whole: Option<u64>,
    /// Its standard error closed: the process is ending.
    exiting: bool,
    /// The process is over, and whether it ended well: finished, or its output whole.
    reaped: Option<bool>,
    failed: Option<String>,
    /// The status of a refusal the worker said.
    refused: Option<Status>,
    cancelled: bool,
    taken: u64,
    given: u64,
}

impl State {
    /// Whether more of the worker's output is read.
    fn room(&self) -> bool {
        self.output.len() < ROOM && (self.held < HELD || self.output.is_empty())
    }

    /// Whether all it said it wrote was read. A container's bytes past that are not waited for; frames past it are
    /// no answer that was said whole.
    fn whole_read(&self) -> bool {
        self.whole.is_some_and(|whole| {
            if self.framed {
                self.read == whole
            } else {
                self.read >= whole
            }
        })
    }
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

/// A chain run by the worker program, as a run of the host's.
pub struct WorkerFlow {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
    /// A container's, known from the start; a `cues` track's once the worker said it.
    description: Option<Map>,
}

impl core::fmt::Debug for WorkerFlow {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("WorkerFlow").finish_non_exhaustive()
    }
}

impl WorkerFlow {
    /// Starts `program` for `open`, a whole chain from a container to a container or a still, or `split` to `cues`.
    ///
    /// # Errors
    ///
    /// The program could not be started, or `text_track` is what a run in this process refuses.
    pub fn start(
        program: &std::path::Path,
        open: &Open,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<WorkerFlow, ProviderError> {
        let framed = super::cued(open);
        if framed {
            super::pipeline::text_track(open)?;
        }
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
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| cibucan::error::internal("no stdout"))?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| cibucan::error::internal("no stderr"))?;
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                framed,
                input: VecDeque::with_capacity(ROOM),
                input_ended: false,
                writing: false,
                quiet_since: None,
                quiet: QUIET,
                output: VecDeque::with_capacity(ROOM),
                held: 0,
                output_ended: false,
                read: 0,
                whole: None,
                exiting: false,
                reaped: None,
                failed: None,
                refused: None,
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
                if framed {
                    read_frames(&reading, stdout);
                } else {
                    read_bytes(&reading, stdout);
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
                        if state.whole_read() {
                            state.output_ended = true;
                        }
                        drop(state);
                        telling.changed.notify_all();
                        (telling.wake)();
                    } else if let Some(error) = failure_said(line) {
                        let mut state = telling.state();
                        if state.failed.is_none() {
                            state.refused = Some(error.status);
                            state.failed = Some(error.message().to_string());
                        }
                    } else if !line.is_empty() {
                        last = Some(line.to_string());
                    }
                });
                let mut state = telling.state();
                state.exiting = true;
                if state.whole.is_none()
                    && let Some(last) = last
                {
                    state
                        .failed
                        .get_or_insert_with(|| format!("the worker failed: {last}"));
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
        let description = (!framed).then(|| {
            let essence = open
                .edges
                .last()
                .and_then(|last| last.split_once('.'))
                .map(|(_, essence)| essence.to_string())
                .unwrap_or_default();
            let mut description = Map::new();
            description.set(cibucan::model::bytes::TYPE, essence.as_str());
            description
        });
        Ok(WorkerFlow {
            shared,
            threads: alloc::vec![writer, reader, teller, watcher],
            description,
        })
    }
}

/// The reader of a whole chain's worker: its output is the made container's bytes.
fn read_bytes(reading: &Arc<Shared>, mut stdout: ChildStdout) {
    let returned = Arc::clone(reading);
    let pool = Pool::with_return(
        ROOM + 2,
        UNIT_BYTES,
        // Under the lock, so the reader cannot miss it between looking and waiting; nothing here lets a unit go
        // while holding it.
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
                if state.room()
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
                reading.changed.notify_all();
                (reading.wake)();
                return;
            }
            Ok(count) => {
                unit.set_len(0, count as u64);
                state.output.push_back(Item::Unit(unit));
                state.quiet_since = None;
                state.read += count as u64;
                if state.whole_read() {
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
}

/// The worker's standard output, each read of which begins its quiet time anew: a large frame takes many.
struct Heard<'a> {
    stdout: ChildStdout,
    shared: &'a Shared,
}

impl Read for Heard<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let count = self.stdout.read(bytes)?;
        if count > 0 {
            self.shared.state().quiet_since = None;
        }
        Ok(count)
    }
}

/// The reader of a worker that answers in frames. What is no frame ends the worker, and the run in words.
fn read_frames(reading: &Shared, stdout: ChildStdout) {
    let mut from = Heard {
        stdout,
        shared: reading,
    };
    loop {
        let mut state = reading.state();
        while !state.cancelled && !state.room() {
            state = reading
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if state.cancelled {
            return;
        }
        drop(state);
        let doing = super::watch::doing(|| "worker: reading its output".to_string());
        let next = frames::read(&mut from);
        drop(doing);
        let mut state = reading.state();
        if state.cancelled {
            return;
        }
        // Whether the worker has nothing more to be heard, and is ended for it.
        let mut end = false;
        match next {
            Ok(Some((frame, bytes))) => {
                state.read += bytes;
                match frame {
                    Frame::Said(description) => state.output.push_back(Item::Said(description)),
                    Frame::Unit(unit) => {
                        state.held += unit.bytes(0).map_or(0, <[u8]>::len);
                        state.output.push_back(Item::Unit(unit));
                    }
                    Frame::Failure(error) => {
                        state.refused = Some(error.status);
                        state.failed = Some(error.message().to_string());
                        end = true;
                    }
                }
                if end || state.whole_read() {
                    state.output_ended = true;
                }
            }
            Ok(None) => state.output_ended = true,
            Err(why) => {
                state.failed = Some(why);
                state.output_ended = true;
                end = true;
            }
        }
        let over = state.output_ended;
        drop(state);
        if end {
            let _ = reading
                .child
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .kill();
        }
        reading.changed.notify_all();
        (reading.wake)();
        if over {
            return;
        }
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
        let pressed =
            (!state.input.is_empty() || state.writing || state.input_ended) && state.room();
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
    let ended = {
        let mut child = shared.child.lock().unwrap_or_else(PoisonError::into_inner);
        // Its standard error closed as it ends; one still running past its time is ended.
        if !exiting {
            let _ = child.kill();
        }
        child.wait().ok()
    };
    let ended_well = ended.is_some_and(|status| status.success());
    let mut state = shared.state();
    let whole = state.whole_read();
    let well = if state.framed {
        // Frames that were not said whole are no answer, however the process ended.
        if !whole && state.failed.is_none() {
            state.failed = Some(match ended {
                Some(status) => {
                    format!("the worker ended ({status}) before its answer was whole")
                }
                None => "the worker's answer was not whole".to_string(),
            });
        }
        whole && state.refused.is_none()
    } else {
        whole || (ended_well && state.failed.is_none())
    };
    state.reaped = Some(well);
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
        if matches!(state.output.front(), Some(Item::Said(_))) {
            bits |= readiness::CHANGED;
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
        // A description is told with the first units it holds for, and no unit of the one after it goes with them.
        let mut changed = 0;
        if matches!(state.output.front(), Some(Item::Said(_)))
            && let Some(Item::Said(description)) = state.output.pop_front()
        {
            self.description = Some(description);
            changed = moved::CHANGED;
        }
        for at in 0..units.capacity() {
            if units.is_filled(at) {
                continue;
            }
            if !matches!(state.output.front(), Some(Item::Unit(_))) {
                break;
            }
            let Some(Item::Unit(unit)) = state.output.pop_front() else {
                break;
            };
            let bytes = unit.bytes(0).map_or(0, <[u8]>::len);
            if let Err(unit) = units.put_at(at, unit) {
                state.output.push_front(Item::Unit(unit));
                break;
            }
            state.held = state.held.saturating_sub(bytes);
            count += 1;
        }
        state.given += count;
        // Over once its output ended and the process was waited for, which takes no longer than its quiet time.
        let ended = state.output_ended && state.output.is_empty();
        let reaped = state.reaped.filter(|_| ended);
        let framed = state.framed;
        let failed = state.failed.clone();
        let refused = state.refused;
        drop(state);
        self.shared.changed.notify_all();
        match reaped {
            Some(true) => Ok(count | changed | moved::ENDED),
            // Screens taken by this call are given; why it failed is said by the next.
            Some(false) if framed && count > 0 => Ok(count | changed),
            Some(false) => {
                let why = failed.unwrap_or_else(|| "the worker failed".to_string());
                // What the chain says keeps its status; a worker that failed is an internal error, as for a conversion.
                Err(match refused {
                    Some(status) => ProviderError::new(status, &why),
                    None => cibucan::error::internal(&why),
                })
            }
            None => Ok(count | changed),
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
        if let Some(description) = &self.description {
            return Ok(description.clone());
        }
        self.shared
            .state()
            .output
            .iter()
            .find_map(|item| match item {
                Item::Said(description) => Some(description.clone()),
                Item::Unit(_) => None,
            })
            .ok_or_else(|| cibucan::error::not_found("that output is not described yet"))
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
