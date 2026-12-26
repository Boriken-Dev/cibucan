//! How fast a chain of the engine's steps runs, against the `ffmpeg` program with the same codecs and device.
//!
//! ```text
//! CIBUCAN_BENCH_FFMPEG=/path/to/ffmpeg cargo bench -p cibucan-ffmpeg --bench speed
//! ```
//!
//! Inputs are made here: 120 pictures at 30 a second with sound (40 at 4K, to stay under a gigabyte), 720p, 1080p
//! and 4K, still (a gradient that moves) and busy (new noise in every picture, about a megabyte a 1080p picture,
//! which no rate holds down). Each is converted H.264 to H.264 at a rate, and copied, through cibucan in this
//! process, through the worker, and by `ffmpeg` itself; 1080p still also on the device that proved itself (busy
//! pictures are more than this machine's device takes, under `ffmpeg` as well: see the README). Then one decode
//! feeds three encodes through shares, against three whole runs at once. Printed as Markdown tables.

#![allow(missing_docs)]

extern crate alloc;

use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Instant;

use cibucan::guatiao::library::ProviderError;
use cibucan::model::{Described, Limit, Open, compare};
use cibucan::run::{Chain, Drain, Ended, Feed, Gone, Options, Waker};
use cibucan::unit::{Slots, Unit, unit_of_vec};
use cibucan::{BYTES, Source, into_run};
use cibucan_ffmpeg::steps::sample::{self, Sample};
use cibucan_ffmpeg::steps::{Library, Pipeline, Timing, WorkerFlow};
use cibucan_media::forms::{PICTURE, PictureDescription, TimeBase, layout};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

/// Pictures of each input, and of 4K ones.
const PICTURES: u32 = 120;
const PICTURES_4K: u32 = 40;
const RATE: u32 = 30;

struct Bytes(Vec<Unit>);

impl Bytes {
    fn of(bytes: &[u8]) -> Bytes {
        Bytes(
            bytes
                .chunks(256 * 1024)
                .rev()
                .map(|chunk| unit_of_vec(chunk.to_vec()))
                .collect(),
        )
    }
}

impl Feed for Bytes {
    fn feed(&mut self, out: &mut Slots, _waker: &Waker) -> Result<bool, ProviderError> {
        while let Some(unit) = self.0.pop() {
            if let Err(unit) = out.put(unit) {
                self.0.push(unit);
                break;
            }
        }
        Ok(!self.0.is_empty())
    }
}

struct Count(Arc<Mutex<usize>>);

impl Drain for Count {
    fn take(&mut self, _output: u32, unit: Unit) -> Result<(), Gone> {
        *self.0.lock().unwrap() += unit.bytes(0).map_or(0, <[u8]>::len);
        Ok(())
    }
}

/// What a run cost.
#[derive(Clone, Copy)]
struct Cost {
    wall: Duration,
    cpu: Duration,
    peak_mb: f64,
    bytes: usize,
}

/// Watches process `pid` until `done`: its processor time and its largest memory, looked at every 20 ms.
fn watch(pid: u32, done: Arc<AtomicBool>) -> std::thread::JoinHandle<(u64, u64)> {
    watch_every(pid, done, Duration::from_millis(20))
}

/// Watches as [`watch`] does, every `every`.
fn watch_every(
    pid: u32,
    done: Arc<AtomicBool>,
    every: Duration,
) -> std::thread::JoinHandle<(u64, u64)> {
    std::thread::spawn(move || {
        let pid = Pid::from_u32(pid);
        let mut system = System::new();
        let (mut cpu, mut peak) = (0, 0);
        loop {
            let finished = done.load(Ordering::SeqCst);
            system.refresh_processes_specifics(
                ProcessesToUpdate::Some(&[pid]),
                true,
                ProcessRefreshKind::nothing().with_cpu().with_memory(),
            );
            if let Some(process) = system.process(pid) {
                cpu = cpu.max(process.accumulated_cpu_time());
                peak = peak.max(process.memory());
            }
            if finished {
                return (cpu, peak);
            }
            std::thread::sleep(every);
        }
    })
}

/// How often the watcher looks at this process: each look costs this process milliseconds of its own time on
/// Windows, where the system lists every process to find one.
const LOOK_HERE: Duration = Duration::from_millis(250);

/// The processor time, in microseconds, one look of the watcher costs this process: measured over 20 looks.
fn look_costs(pid: u32) -> u64 {
    let mut system = System::new();
    let own = |system: &mut System| {
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[Pid::from_u32(pid)]),
            true,
            ProcessRefreshKind::nothing().with_cpu().with_memory(),
        );
        system
            .process(Pid::from_u32(pid))
            .map_or(0, |process| process.accumulated_cpu_time())
    };
    let before = own(&mut system);
    for _ in 0..20 {
        own(&mut system);
    }
    own(&mut system).saturating_sub(before) * 1000 / 21
}

fn open(edges: &[&str], holds: Vec<Limit>) -> Open {
    Open {
        edges: edges.iter().map(ToString::to_string).collect(),
        inputs: vec![Described::new(BYTES)],
        holds: vec![holds],
        ..Open::default()
    }
}

/// Runs `runs` (each a whole chain over `input`) at once in this process; answers the cost and the timings.
/// Runs of each way: the one of median time is kept, as one run on a busy machine is too uneven to compare.
const TIMES: usize = 3;

/// `measure` run [`TIMES`] times: the run of median time.
fn median<T>(mut measure: impl FnMut() -> T, wall: impl Fn(&T) -> Duration) -> T {
    let mut runs: Vec<T> = (0..TIMES).map(|_| measure()).collect();
    runs.sort_by_key(|run| wall(run));
    runs.swap_remove(TIMES / 2)
}

fn in_process(library: &Library, runs: &[Open], input: &[u8]) -> (Cost, Vec<Timing>) {
    median(|| in_process_once(library, runs, input), |run| run.0.wall)
}

fn in_process_once(library: &Library, runs: &[Open], input: &[u8]) -> (Cost, Vec<Timing>) {
    let timings = Arc::new(Mutex::new(Vec::new()));
    let mut chain = Chain::new(Options::default());
    let mut counts = Vec::new();
    for open in runs {
        let waker = Waker::new();
        let wake = {
            let waker = waker.clone();
            Arc::new(move || waker.wake())
        };
        let pipeline = Pipeline::open(library, open, wake)
            .expect("opened")
            .reporting(Arc::clone(&timings));
        let fed = chain.feed(Box::new(Bytes::of(input)));
        let stage = chain.stage(
            into_run(pipeline),
            vec![Source {
                stage: None,
                at: fed,
            }],
            waker,
        );
        let count = Arc::new(Mutex::new(0));
        chain.drain(
            Source {
                stage: Some(stage),
                at: 0,
            },
            Box::new(Count(Arc::clone(&count))),
            0,
        );
        counts.push(count);
    }
    let cost = measured_here(|| {
        let ended = chain.start().expect("started").wait();
        assert!(matches!(ended, Ended::Finished), "{ended:?}");
    });
    let bytes = counts.iter().map(|count| *count.lock().unwrap()).sum();
    let timings = core::mem::take(&mut *timings.lock().unwrap());
    (Cost { bytes, ..cost }, timings)
}

/// The cost of `work` in this process: its processor time from the system's count, before and after.
fn measured_here(work: impl FnOnce()) -> Cost {
    let pid = std::process::id();
    let mut system = System::new();
    let refresh = |system: &mut System| {
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[Pid::from_u32(pid)]),
            true,
            ProcessRefreshKind::nothing().with_cpu().with_memory(),
        );
        system
            .process(Pid::from_u32(pid))
            .map_or((0, 0), |process| {
                (process.accumulated_cpu_time(), process.memory())
            })
    };
    // The watcher runs in this process, so its own time is counted here: it looks seldom, and what its looks
    // cost, measured first, is taken off.
    let look = look_costs(pid);
    let (cpu_before, memory_before) = refresh(&mut system);
    let done = Arc::new(AtomicBool::new(false));
    let watcher = watch_every(pid, Arc::clone(&done), LOOK_HERE);
    let began = Instant::now();
    work();
    let wall = began.elapsed();
    done.store(true, Ordering::SeqCst);
    let (_, peak) = watcher.join().expect("watched");
    let (cpu_after, _) = refresh(&mut system);
    let looks = wall.as_millis() as u64 / LOOK_HERE.as_millis() as u64 + 3;
    let watching = Duration::from_micros(look * looks);
    Cost {
        wall,
        cpu: Duration::from_millis(cpu_after.saturating_sub(cpu_before)).saturating_sub(watching),
        peak_mb: peak.saturating_sub(memory_before) as f64 / 1_048_576.0,
        bytes: 0,
    }
}

/// Runs `open` in the worker over `input`.
fn in_worker(open: &Open, input: &[u8]) -> Cost {
    median(|| in_worker_once(open, input), |cost| cost.wall)
}

fn in_worker_once(open: &Open, input: &[u8]) -> Cost {
    let waker = Waker::new();
    let wake = {
        let waker = waker.clone();
        Arc::new(move || waker.wake())
    };
    let program = PathBuf::from(env!("CARGO_BIN_EXE_cibucan-ffmpeg-worker"));
    let flow = WorkerFlow::start(&program, open, wake).expect("the worker");
    let pid = flow.id();
    let mut chain = Chain::new(Options::default());
    let fed = chain.feed(Box::new(Bytes::of(input)));
    let stage = chain.stage(
        into_run(flow),
        vec![Source {
            stage: None,
            at: fed,
        }],
        waker,
    );
    let count = Arc::new(Mutex::new(0));
    chain.drain(
        Source {
            stage: Some(stage),
            at: 0,
        },
        Box::new(Count(Arc::clone(&count))),
        0,
    );
    let done = Arc::new(AtomicBool::new(false));
    let watcher = watch(pid, Arc::clone(&done));
    let began = Instant::now();
    let ended = chain.start().expect("started").wait();
    let wall = began.elapsed();
    done.store(true, Ordering::SeqCst);
    assert!(matches!(ended, Ended::Finished), "{ended:?}");
    let (cpu, peak) = watcher.join().expect("watched");
    let bytes = *count.lock().unwrap();
    Cost {
        wall,
        cpu: Duration::from_millis(cpu),
        peak_mb: peak as f64 / 1_048_576.0,
        bytes,
    }
}

/// Runs the `ffmpeg` program with `arguments` between its standard input and output, `runs` at once.
fn by_ffmpeg(ffmpeg: &str, arguments: &[String], input: &[u8], runs: usize) -> Cost {
    median(
        || by_ffmpeg_once(ffmpeg, arguments, input, runs),
        |cost| cost.wall,
    )
}

fn by_ffmpeg_once(ffmpeg: &str, arguments: &[String], input: &[u8], runs: usize) -> Cost {
    let began = Instant::now();
    let mut running = Vec::new();
    for _ in 0..runs {
        let mut child = Command::new(ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostdin",
                "-i",
                "pipe:0",
            ])
            .args(arguments)
            .arg("pipe:1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("ffmpeg runs");
        let done = Arc::new(AtomicBool::new(false));
        let watcher = watch(child.id(), Arc::clone(&done));
        let mut stdin = child.stdin.take().expect("its input");
        let bytes = input.to_vec();
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
        });
        let mut stdout = child.stdout.take().expect("its output");
        let reader = std::thread::spawn(move || {
            let mut kept = Vec::new();
            let _ = stdout.read_to_end(&mut kept);
            kept.len()
        });
        running.push((child, done, watcher, writer, reader));
    }
    let mut cost = Cost {
        wall: Duration::ZERO,
        cpu: Duration::ZERO,
        peak_mb: 0.0,
        bytes: 0,
    };
    for (mut child, done, watcher, writer, reader) in running {
        writer.join().expect("written");
        cost.bytes += reader.join().expect("read");
        assert!(child.wait().expect("ended").success());
        done.store(true, Ordering::SeqCst);
        let (cpu, peak) = watcher.join().expect("watched");
        cost.cpu += Duration::from_millis(cpu);
        cost.peak_mb += peak as f64 / 1_048_576.0;
    }
    cost.wall = began.elapsed();
    cost
}

fn quantile(calls: &mut [u32], at: f64) -> f64 {
    if calls.is_empty() {
        return 0.0;
    }
    calls.sort_unstable();
    let place = ((calls.len() - 1) as f64 * at).round() as usize;
    f64::from(calls[place]) / 1000.0
}

/// Each part's p50 and p99 in microseconds, by what it timed.
fn stages(timings: &[Timing]) -> String {
    let mut by_name: Vec<(&str, Vec<u32>)> = Vec::new();
    for timing in timings {
        match by_name.iter_mut().find(|(name, _)| *name == timing.name) {
            Some((_, calls)) => calls.extend(&timing.calls),
            None => by_name.push((timing.name, timing.calls.clone())),
        }
    }
    by_name
        .iter_mut()
        .filter(|(_, calls)| !calls.is_empty())
        .map(|(name, calls)| {
            format!(
                "{name} {:.0}/{:.0}",
                quantile(calls, 0.5),
                quantile(calls, 0.99)
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn row(pictures: u32, what: &str, way: &str, cost: Cost, control: Option<Cost>, timings: &str) {
    let fps = f64::from(pictures) / cost.wall.as_secs_f64();
    let against = control.map_or("".to_string(), |control| {
        format!(
            "{:+.1}%",
            (control.wall.as_secs_f64() / cost.wall.as_secs_f64() - 1.0) * 100.0
        )
    });
    println!(
        "| {what} | {way} | {fps:.0} | {against} | {:.2} | {:.0} | {} | {timings} |",
        cost.cpu.as_secs_f64(),
        cost.peak_mb,
        cost.bytes / 1024
    );
}

fn main() {
    let ffmpeg = std::env::var("CIBUCAN_BENCH_FFMPEG").unwrap_or_else(|_| "ffmpeg".to_string());
    let library = Library::default();
    let found = library.found().expect("the libraries");
    let software = found
        .encoders
        .iter()
        .filter(|proven| proven.picture && proven.codec == "h264" && !proven.hardware)
        .map(|proven| proven.name.clone())
        .next()
        .expect("an encoder of H.264 on the processor");
    let device = found
        .devices
        .iter()
        .find(|device| device.decodes.iter().any(|codec| codec == "h264"));
    let surface_encoder = device.and_then(|device| {
        found
            .encoders
            .iter()
            .find(|proven| proven.codec == "h264" && proven.surfaces.contains(&device.surface))
    });
    println!(
        "encoder `{software}`; device {:?} with `{:?}`",
        device.map(|device| &device.kind),
        surface_encoder.map(|proven| &proven.name)
    );
    println!();
    println!("| input | way | fps | vs ffmpeg | CPU s | peak MB | out KiB | p50/p99 µs |");
    println!("|---|---|---:|---:|---:|---:|---:|---|");
    for (width, height, kbps) in [
        (1280, 720, 2_500_u64),
        (1920, 1080, 5_000),
        (3840, 2160, 15_000),
    ] {
        let pictures = if height > 1080 { PICTURES_4K } else { PICTURES };
        for busy in [false, true] {
            let made = Instant::now();
            let input = sample::make(
                &library,
                &Sample {
                    rate: RATE,
                    pictures,
                    busy,
                    encoder: Some(software.clone()),
                    bit_rate: Some(kbps * 2000),
                    ..Sample::new("video/mp2t", width, height)
                },
            )
            .expect("an input");
            let name = format!("{height}p {}", if busy { "busy" } else { "still" });
            eprintln!(
                "{name}: {} KiB made in {:?}",
                input.len() / 1024,
                made.elapsed()
            );

            let encode = format!("encode.{software}");
            let holds = vec![Limit::new("bit_rate", compare::AT_MOST, kbps * 1000)];
            let edges = ["split", "decode", encode.as_str(), "join2.video/mp2t"];
            let words: Vec<String> = [
                "-c:v",
                &software,
                "-allow_skip_frames",
                "0",
                "-b:v",
                &format!("{kbps}k"),
                "-g",
                "60",
                "-c:a",
                "copy",
                "-f",
                "mpegts",
            ]
            .iter()
            .map(ToString::to_string)
            .collect();
            let control = by_ffmpeg(&ffmpeg, &words, &input, 1);
            let (here, timings) = in_process(&library, &[open(&edges, holds.clone())], &input);
            let worker = in_worker(&open(&edges, holds.clone()), &input);
            let what = format!("{name} → H.264 {kbps}k");
            row(
                pictures,
                &what,
                "cibucan",
                here,
                Some(control),
                &stages(&timings),
            );
            row(pictures, &what, "worker", worker, Some(control), "");
            row(pictures, &what, "ffmpeg", control, None, "");

            let copy_words: Vec<String> = ["-c", "copy", "-f", "mpegts"]
                .iter()
                .map(ToString::to_string)
                .collect();
            let control = by_ffmpeg(&ffmpeg, &copy_words, &input, 1);
            let (here, timings) = in_process(
                &library,
                &[open(&["split", "join2.video/mp2t"], Vec::new())],
                &input,
            );
            let worker = in_worker(&open(&["split", "join2.video/mp2t"], Vec::new()), &input);
            let what = format!("{name} copy");
            row(
                pictures,
                &what,
                "cibucan",
                here,
                Some(control),
                &stages(&timings),
            );
            row(pictures, &what, "worker", worker, Some(control), "");
            row(pictures, &what, "ffmpeg", control, None, "");

            if let (Some(_), Some(_), 1080, true) = (device, surface_encoder, height, busy) {
                eprintln!(
                    "{name} on the device: not run; its pictures are more than the device's decoder takes, and \
                     its encoder stops answering on them, under `ffmpeg` as well"
                );
            } else if let (Some(device), Some(encoder), 1080) = (device, surface_encoder, height) {
                let decode = format!("decode.{}", device.kind);
                let encode = format!("encode.{}", encoder.name);
                let edges = [
                    "split",
                    decode.as_str(),
                    encode.as_str(),
                    "join2.video/mp2t",
                ];
                let words: Vec<String> = [
                    "-c:v",
                    &encoder.name,
                    "-rate_control",
                    "pc_vbr",
                    "-hw_encoding",
                    "1",
                    "-b:v",
                    &format!("{kbps}k"),
                    "-g",
                    "60",
                    "-c:a",
                    "copy",
                    "-f",
                    "mpegts",
                ]
                .iter()
                .map(ToString::to_string)
                .collect();
                let control = by_ffmpeg_on(&ffmpeg, &device.kind, &device.surface, &words, &input);
                let (here, timings) = in_process(&library, &[open(&edges, holds.clone())], &input);
                let worker = in_worker(&open(&edges, holds.clone()), &input);
                let what = format!("{name} → {} on {}", encoder.name, device.kind);
                row(
                    pictures,
                    &what,
                    "cibucan",
                    here,
                    Some(control),
                    &stages(&timings),
                );
                row(pictures, &what, "worker", worker, Some(control), "");
                row(pictures, &what, "ffmpeg", control, None, "");
            }

            if (height, busy) == (1080, false) {
                tee(&library, &ffmpeg, &software, kbps, &input);
            }
        }
    }
}

/// `ffmpeg` decoding on `device`, its pictures left on `surface`.
fn by_ffmpeg_on(
    ffmpeg: &str,
    device: &str,
    surface: &str,
    arguments: &[String],
    input: &[u8],
) -> Cost {
    median(
        || by_ffmpeg_on_once(ffmpeg, device, surface, arguments, input),
        |cost| cost.wall,
    )
}

fn by_ffmpeg_on_once(
    ffmpeg: &str,
    device: &str,
    surface: &str,
    arguments: &[String],
    input: &[u8],
) -> Cost {
    let mut words = vec![
        "-hwaccel".to_string(),
        device.to_string(),
        "-hwaccel_output_format".to_string(),
        surface.to_string(),
    ];
    let program = ffmpeg.to_string();
    words.extend(["-i".to_string(), "pipe:0".to_string()]);
    words.extend(arguments.iter().cloned());
    let began = Instant::now();
    let mut child = Command::new(&program)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin"])
        .args(&words)
        .arg("pipe:1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("ffmpeg runs");
    let done = Arc::new(AtomicBool::new(false));
    let watcher = watch(child.id(), Arc::clone(&done));
    let mut stdin = child.stdin.take().expect("its input");
    let bytes = input.to_vec();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&bytes);
    });
    let mut kept = Vec::new();
    child
        .stdout
        .take()
        .expect("its output")
        .read_to_end(&mut kept)
        .expect("read");
    writer.join().expect("written");
    assert!(child.wait().expect("ended").success());
    let wall = began.elapsed();
    done.store(true, Ordering::SeqCst);
    let (cpu, peak) = watcher.join().expect("watched");
    Cost {
        wall,
        cpu: Duration::from_millis(cpu),
        peak_mb: peak as f64 / 1_048_576.0,
        bytes: kept.len(),
    }
}

/// One decode handed to three encodes through shares, against three whole runs at once.
fn tee(library: &Library, ffmpeg: &str, software: &str, kbps: u64, input: &[u8]) {
    let encode = format!("encode.{software}");
    let whole = open(
        &["split", "decode", encode.as_str(), "join.video/mp2t"],
        vec![Limit::new("bit_rate", compare::AT_MOST, kbps * 1000)],
    );
    let (three, _) = in_process(library, &[whole.clone(), whole.clone(), whole], input);

    let timings = Arc::new(Mutex::new(Vec::new()));
    let mut chain = Chain::new(Options::default());
    let fed = chain.feed(Box::new(Bytes::of(input)));
    let waker = Waker::new();
    let wake = {
        let waker = waker.clone();
        Arc::new(move || waker.wake())
    };
    let decode =
        Pipeline::open(library, &open(&["split", "decode"], Vec::new()), wake).expect("a decode");
    let decoded = chain.stage(
        into_run(decode),
        vec![Source {
            stage: None,
            at: fed,
        }],
        waker,
    );
    let picture = PictureDescription {
        width: 1920,
        height: 1080,
        layout: layout::YUV420P.to_string(),
        frame_rate: Some(RATE * 1000),
        interlaced: Some(false),
        surface: None,
        time_base: Some(TimeBase::of(1, 90_000)),
        detail: None,
        ..PictureDescription::default()
    };
    let mut counts = Vec::new();
    for _ in 0..3 {
        let waker = Waker::new();
        let wake = {
            let waker = waker.clone();
            Arc::new(move || waker.wake())
        };
        let mut described = Described::new(PICTURE);
        described.description = picture.to_map();
        let encodes = Open {
            edges: vec![encode.clone(), "join.video/mp2t".to_string()],
            inputs: vec![described],
            holds: vec![vec![Limit::new("bit_rate", compare::AT_MOST, kbps * 1000)]],
            ..Open::default()
        };
        let pipeline = Pipeline::open(library, &encodes, wake)
            .expect("an encode")
            .reporting(Arc::clone(&timings));
        let stage = chain.stage(
            into_run(pipeline),
            vec![Source {
                stage: Some(decoded),
                at: 0,
            }],
            waker,
        );
        let count = Arc::new(Mutex::new(0));
        chain.drain(
            Source {
                stage: Some(stage),
                at: 0,
            },
            Box::new(Count(Arc::clone(&count))),
            0,
        );
        counts.push(count);
    }
    let mut shared = measured_here(|| {
        let ended = chain.start().expect("started").wait();
        assert!(matches!(ended, Ended::Finished), "{ended:?}");
    });
    shared.bytes = counts.iter().map(|count| *count.lock().unwrap()).sum();
    let words: Vec<String> = [
        "-an",
        "-c:v",
        software,
        "-allow_skip_frames",
        "0",
        "-b:v",
        &format!("{kbps}k"),
        "-g",
        "60",
        "-f",
        "mpegts",
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    let control = by_ffmpeg(ffmpeg, &words, input, 3);
    let what = "1080p still: 1 decode → 3 encodes";
    row(
        PICTURES,
        what,
        "cibucan, shared",
        shared,
        Some(control),
        &stages(&timings.lock().unwrap()),
    );
    row(PICTURES, what, "cibucan, 3 runs", three, Some(control), "");
    row(PICTURES, what, "ffmpeg, 3 runs", control, None, "");
}
