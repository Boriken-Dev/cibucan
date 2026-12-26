//! `cibucan ways` and `cibucan convert`: a request to the core's planner from a file and what is asked of it, and the
//! chain it plans run from the file to a file beside the target.

extern crate alloc;

use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use core::time::Duration;
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};

use cibucan::guatiao::library::ProviderError;
use cibucan::model::{Edges, Limit, need};
use cibucan::run::{Chain, Drain, Ended, Gone, Options, Waker};
use cibucan::unit::{Slots, Unit, unit_of_vec};
use cibucan::{BYTES, Feed, Plan, Request, Want, plan};
use cibucan_media::limits::Limits;
use cibucan_media::models::Media;

use crate::engines::{self, Engine};
use crate::{Failure, types};

/// What `convert` was asked.
#[derive(Debug)]
pub struct Asked {
    pub input: PathBuf,
    pub output: PathBuf,
    pub to: Option<String>,
    pub from: Option<String>,
    pub limits: Vec<String>,
    pub device: Option<String>,
    pub engines: Vec<PathBuf>,
    pub input_type: Option<String>,
    pub force: bool,
}

/// The bytes read from the input a unit at a time.
const UNIT_BYTES: usize = 64 * 1024;

/// The type of `input`: as given, else by its name or first bytes.
fn input_type(input: &Path, given: Option<&str>) -> Result<String, Failure> {
    if !input.is_file() {
        return Err(Failure::new(
            Failure::ASKED,
            format!("{} is not a file", input.display()),
        ));
    }
    given
        .map(str::to_string)
        .or_else(|| types::of_file(input).map(str::to_string))
        .ok_or_else(|| {
            Failure::new(
                Failure::ASKED,
                format!(
                    "the type of {} is not known by its name or first bytes: give it with --input-type",
                    input.display()
                ),
            )
        })
}

/// `NAME=VALUE`, a whole number, each into `Limits`.
fn limits_of(said: &[String]) -> Result<Limits, Failure> {
    let mut limits = Limits::new();
    for limit in said {
        let (name, value) = limit
            .split_once('=')
            .and_then(|(name, value)| Some((name.trim(), value.trim().parse::<u64>().ok()?)))
            .ok_or_else(|| {
                Failure::new(
                    Failure::ASKED,
                    format!("the limit `{limit}` is not NAME=VALUE with a whole number"),
                )
            })?;
        limits.set(name, value);
    }
    Ok(limits)
}

/// `TIME` in milliseconds: seconds, `M:S` or `H:M:S`, the last with a fraction.
fn millis_of(time: &str) -> Option<u64> {
    let mut total = 0f64;
    let fields: Vec<&str> = time.split(':').collect();
    if fields.is_empty() || fields.len() > 3 {
        return None;
    }
    for (at, field) in fields.iter().enumerate() {
        let value: f64 = field.parse().ok()?;
        if !value.is_finite() || value < 0.0 || (at + 1 < fields.len() && value.fract() != 0.0) {
            return None;
        }
        total = total * 60.0 + value;
    }
    Some((total * 1000.0).round() as u64)
}

/// The edges each engine offers, with `device` kept to: edges that need another device left out, and with
/// `software` every edge that needs one.
fn edges_of(engines: &[Engine], device: Option<&str>) -> Vec<Edges> {
    engines
        .iter()
        .map(|engine| {
            let mut edges = engine.step.edges().unwrap_or_else(|why| Edges {
                step: engine.id.clone(),
                edges: Vec::new(),
                why: Some(why.message().to_string()),
            });
            if let Some(device) = device {
                edges.edges.retain(|edge| {
                    edge.needs
                        .iter()
                        .filter(|needed| needed.kind == need::DEVICE)
                        .all(|needed| device != "software" && needed.name == device)
                });
            }
            edges
        })
        .collect()
}

/// The input's flow: bytes of `kind`, described as the media crate describes a format, and with `kind` as its type
/// when it is not a MIME type.
fn have_of(kind: &str) -> cibucan::model::Described {
    let mut have = cibucan_media::edges::described(&Media {
        format: kind.to_string(),
        properties: Limits::new(),
    });
    if have.property(cibucan::model::bytes::TYPE).is_none() {
        have.description.set(cibucan::model::bytes::TYPE, kind);
    }
    have
}

/// A plan from `kind` to `to` holding `limits`, through `edges`.
fn planned(kind: &str, to: &str, limits: &Limits, edges: &[Edges]) -> Result<Plan, cibucan::NoWay> {
    let mut want = Want::of(BYTES).holding(Limit::exactly(cibucan::model::bytes::TYPE, to));
    for limit in cibucan_media::edges::core_limits(limits) {
        want = want.holding(limit);
    }
    plan(&Request {
        have: vec![have_of(kind)],
        want: vec![want],
        steps: edges.to_vec(),
        ..Request::default()
    })
}

/// Each stage of `plan` in words: its engine and edges.
fn stages(plan: &Plan, engines: &[Engine]) -> String {
    plan.stages
        .iter()
        .map(|stage| {
            let engine = engines
                .get(stage.step as usize)
                .map_or("?", |engine| engine.id.as_str());
            format!("{engine}: {}", stage.edges.join(" + "))
        })
        .collect::<Vec<_>>()
        .join(", then ")
}

/// Every type the engines' edges are seen to give, and every type a name says.
fn types_given(edges: &[Edges]) -> Vec<String> {
    let mut found: Vec<String> = edges
        .iter()
        .flat_map(|edges| &edges.edges)
        .flat_map(|edge| &edge.gives)
        .filter(|output| output.form == BYTES)
        .filter_map(|output| {
            output
                .sets
                .get(cibucan::model::bytes::TYPE)
                .and_then(|value| <&str>::try_from(value).ok().map(str::to_string))
        })
        .collect();
    found.extend(types::known().map(str::to_string));
    found.sort();
    found.dedup();
    found
}

/// `cibucan ways FILE`.
pub fn ways(file: &Path, given: Option<&str>, named: &[PathBuf]) -> Result<(), Failure> {
    let kind = input_type(file, given)?;
    let loaded = engines::load(named);
    let edges = edges_of(&loaded.engines, None);
    println!("{} is {kind}", file.display());
    let mut any = false;
    for to in types_given(&edges) {
        if to == kind {
            continue;
        }
        if let Ok(found) = planned(&kind, &to, &Limits::new(), &edges) {
            any = true;
            println!(
                "  {to}: {} (cost {})",
                stages(&found, &loaded.engines),
                found.cost
            );
        }
    }
    if !any {
        return Err(Failure::new(
            Failure::NO_WAY,
            format!(
                "no way from {kind} through the {} engines loaded",
                loaded.engines.len()
            ),
        ));
    }
    Ok(())
}

/// Reads the input into units, and counts what it read.
struct FileFeed {
    file: Box<dyn Read + Send>,
    read: Arc<AtomicU64>,
    ended: bool,
}

impl Feed for FileFeed {
    fn feed(&mut self, out: &mut Slots, _waker: &Waker) -> Result<bool, ProviderError> {
        while !self.ended && !out.is_full() {
            let mut bytes = vec![0u8; UNIT_BYTES];
            let mut got = 0;
            while got < bytes.len() {
                match self.file.read(&mut bytes[got..]) {
                    Ok(0) => break,
                    Ok(read) => got += read,
                    Err(why) if why.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(why) => {
                        return Err(cibucan::error::gone(&format!(
                            "the input could not be read: {why}"
                        )));
                    }
                }
            }
            if got == 0 {
                self.ended = true;
                break;
            }
            bytes.truncate(got);
            self.read.fetch_add(got as u64, Ordering::Relaxed);
            if out.put(unit_of_vec(bytes)).is_err() {
                return Err(cibucan::error::gone(
                    "a full queue refused a unit it had room for",
                ));
            }
        }
        Ok(!self.ended)
    }
}

/// Writes what comes out to the file beside the target; what failed is kept for the words.
struct FileDrain {
    file: std::io::BufWriter<std::fs::File>,
    failed: Arc<std::sync::Mutex<Option<String>>>,
}

impl Drain for FileDrain {
    fn take(&mut self, _output: u32, unit: Unit) -> Result<(), Gone> {
        let bytes = unit.bytes(0).unwrap_or(&[]);
        self.file.write_all(bytes).map_err(|why| {
            if let Ok(mut failed) = self.failed.lock() {
                *failed = Some(why.to_string());
            }
            Gone
        })
    }
}

impl Drop for FileDrain {
    fn drop(&mut self) {
        if let Err(why) = self.file.flush()
            && let Ok(mut failed) = self.failed.lock()
        {
            failed.get_or_insert(why.to_string());
        }
    }
}

/// The name a conversion is written under beside `target` until it is whole.
fn beside(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map_or("output".into(), |name| name.to_string_lossy().into_owned());
    target.with_file_name(format!(".{name}.cibucan-{}.part", std::process::id()))
}

/// Says on standard error, while `done` is not set, how much of `length` bytes was read.
fn progress(
    read: Arc<AtomicU64>,
    length: u64,
    done: Arc<AtomicBool>,
) -> Option<std::thread::JoinHandle<()>> {
    if !std::io::stderr().is_terminal() {
        return None;
    }
    std::thread::Builder::new()
        .name("cibucan progress".into())
        .spawn(move || {
            while !done.load(Ordering::Relaxed) {
                let got = read.load(Ordering::Relaxed);
                let share = got.saturating_mul(100).checked_div(length).unwrap_or(100);
                eprint!("\r{share:>3}% of the input read, {} MiB", got >> 20);
                std::thread::park_timeout(Duration::from_millis(250));
            }
            eprintln!();
        })
        .ok()
}

/// `cibucan convert`.
pub fn convert(asked: &Asked) -> Result<(), Failure> {
    let kind = input_type(&asked.input, asked.input_type.as_deref())?;
    let to = asked
        .to
        .clone()
        .or_else(|| types::of_name(&asked.output).map(str::to_string))
        .ok_or_else(|| {
            Failure::new(
                Failure::ASKED,
                format!(
                    "the type to make is not said by {}: give it with --to",
                    asked.output.display()
                ),
            )
        })?;
    let limits = limits_of(&asked.limits)?;
    if asked.output.exists() && !asked.force {
        return Err(Failure::new(
            Failure::THERE,
            format!(
                "{} is there: --force writes over it",
                asked.output.display()
            ),
        ));
    }
    let loaded = engines::load(&asked.engines);
    let edges = edges_of(&loaded.engines, asked.device.as_deref());
    let found = planned(&kind, &to, &limits, &edges).map_err(|refused| {
        Failure::new(
            Failure::NO_WAY,
            format!(
                "no way from {kind} to {to} through the {} engines loaded: {refused}",
                loaded.engines.len()
            ),
        )
    })?;

    let file = std::fs::File::open(&asked.input).map_err(|why| {
        Failure::new(Failure::FAILED, format!("{}: {why}", asked.input.display()))
    })?;
    let length = file.metadata().map_or(0, |meta| meta.len());
    let input: Box<dyn Read + Send> = match &asked.from {
        // An MP4 whose `moov` comes last cannot be read as a stream: it is read as one from its beginning.
        None => {
            let mut file = file;
            let last = cibucan_kit::slice::moov_last(&mut file).map_err(|why| {
                Failure::new(Failure::ASKED, format!("{}: {why}", asked.input.display()))
            })?;
            if last {
                let slice = cibucan_kit::slice::open(file, 0).map_err(|why| {
                    Failure::new(Failure::ASKED, format!("{}: {why}", asked.input.display()))
                })?;
                Box::new(slice)
            } else {
                Box::new(file)
            }
        }
        Some(time) => {
            let at_ms = millis_of(time).ok_or_else(|| {
                Failure::new(
                    Failure::ASKED,
                    format!("`{time}` is not a time: seconds, M:S or H:M:S"),
                )
            })?;
            let slice = cibucan_kit::slice::open(file, at_ms).map_err(|why| {
                Failure::new(Failure::ASKED, format!("{}: {why}", asked.input.display()))
            })?;
            eprintln!("begun at {} ms", slice.begins_at_ms());
            Box::new(slice)
        }
    };

    let partial = beside(&asked.output);
    let written = std::fs::File::create(&partial)
        .map_err(|why| Failure::new(Failure::FAILED, format!("{}: {why}", partial.display())))?;
    let read = Arc::new(AtomicU64::new(0));
    let failed = Arc::new(std::sync::Mutex::new(None));
    let have = vec![have_of(&kind)];
    let steps: Vec<&dyn cibucan::Step> =
        loaded.engines.iter().map(|engine| &**engine.step).collect();
    let ended = Chain::of_plan(
        &found,
        &have,
        &steps,
        vec![Box::new(FileFeed {
            file: input,
            read: Arc::clone(&read),
            ended: false,
        })],
        Options::default(),
    )
    .and_then(|mut chain| {
        chain.drain(
            found.outputs[0],
            Box::new(FileDrain {
                file: std::io::BufWriter::new(written),
                failed: Arc::clone(&failed),
            }),
            0,
        );
        chain.start()
    })
    .map(|running| {
        let done = Arc::new(AtomicBool::new(false));
        let shown = progress(Arc::clone(&read), length, Arc::clone(&done));
        let ended = running.wait();
        done.store(true, Ordering::Relaxed);
        if let Some(shown) = shown {
            shown.thread().unpark();
            let _ = shown.join();
        }
        ended
    });
    let write_failed = failed.lock().ok().and_then(|mut failed| failed.take());
    let outcome = match (ended, write_failed) {
        (Ok(Ended::Finished), None) => std::fs::rename(&partial, &asked.output).map_err(|why| {
            format!(
                "{} could not be named {}: {why}",
                partial.display(),
                asked.output.display()
            )
        }),
        (_, Some(why)) => Err(format!("{} could not be written: {why}", partial.display())),
        (Ok(Ended::Failed { stage, error, .. }), None) => Err(format!(
            "the conversion failed{}: {}",
            stage.map_or(" reading the input".to_string(), |stage| format!(
                " in {}",
                stages_at(&found, &loaded.engines, stage)
            )),
            error.message()
        )),
        (Ok(other), None) => Err(format!("the conversion did not finish: {other:?}")),
        (Err(why), None) => Err(format!("the conversion did not open: {}", why.message())),
    };
    outcome.map_err(|words| {
        let _ = std::fs::remove_file(&partial);
        Failure::new(Failure::FAILED, words)
    })?;
    eprintln!(
        "{} made through {}",
        asked.output.display(),
        stages(&found, &loaded.engines)
    );
    Ok(())
}

/// Stage `at` of `plan` in words.
fn stages_at(plan: &Plan, engines: &[Engine], at: usize) -> String {
    plan.stages.get(at).map_or_else(
        || format!("stage {at}"),
        |stage| {
            let engine = engines
                .get(stage.step as usize)
                .map_or("?", |engine| engine.id.as_str());
            format!("{engine} ({})", stage.edges.join(" + "))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_is_read_in_seconds_minutes_and_hours() {
        assert_eq!(millis_of("90"), Some(90_000));
        assert_eq!(millis_of("1:30.5"), Some(90_500));
        assert_eq!(millis_of("1:00:00"), Some(3_600_000));
        assert_eq!(millis_of("1.5:00"), None);
        assert_eq!(millis_of("-1"), None);
        assert_eq!(millis_of("soon"), None);
    }

    #[test]
    fn a_limit_is_a_name_and_a_whole_number() {
        assert!(limits_of(&["max_height=720".into()]).is_ok());
        assert!(limits_of(&["max_height".into()]).is_err());
        assert!(limits_of(&["max_height=tall".into()]).is_err());
    }
}
