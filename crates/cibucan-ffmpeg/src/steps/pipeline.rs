//! A run of one or several of FFmpeg's steps joined: their parts in a line, each output handed to the next part's
//! input by reference within one call, never through the runner. A run that begins with `split` and ends with a
//! join of two tracks hands the container's main sound track to the join as it is.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use cibucan::Flow;
use cibucan::guatiao::library::ProviderError;
use cibucan::guatiao::{FromValue, Map, Value};
use cibucan::kinds::{moved, readiness};
use cibucan::model::{Ask, Limit, Open, Progress, compare};
use cibucan::unit::{Batch, Unit};

use super::Library;
use super::colour::Colour;
use super::parts::{
    Asked, Decode, Download, Encode, Filter, Join, Part, Reading, Split, Timing, Tracks, Wake,
};
use super::still::{self, Still, Wanted};
use super::subtitles::Cues;

/// Units a run holds ready on each output.
const READY: usize = 16;

/// A part of a run, and one of its outputs or inputs.
pub(crate) type Place = (usize, u32);

/// Where units go: from a part's output to another part's input.
struct Route {
    from: (usize, u32),
    to: (usize, u32),
    held: Option<Unit>,
    described: bool,
    /// The giver's changes of description already told to the taker.
    seen: u64,
    ended: bool,
}

impl Route {
    fn between(from: (usize, u32), to: (usize, u32)) -> Route {
        Route {
            from,
            to,
            held: None,
            described: false,
            seen: 0,
            ended: false,
        }
    }
}

/// One or several steps of FFmpeg's, joined, as a run.
pub struct Pipeline {
    parts: Vec<Box<dyn Part>>,
    routes: Vec<Route>,
    /// Where each input of the run goes.
    inputs: Vec<(usize, u32)>,
    ready: Vec<VecDeque<Unit>>,
    changed: Vec<bool>,
    told: Vec<bool>,
    /// The last part's changes of description already told, by output.
    seen: Vec<u64>,
    /// The description of the units handed out since the last change told, by output: what `describe` answers.
    said: Vec<Option<Map>>,
    /// What its parts ask of what feeds the run.
    asks: Vec<Ask>,
    /// Asked to give what it holds: the next part to ask, once every part before it gave what it held.
    giving: Option<usize>,
    failed: Option<ProviderError>,
    wake: Wake,
    taken: u64,
    given: u64,
    edges: Vec<String>,
    /// Where its timings go when it is dropped, for a host that measures it.
    report: Option<Arc<std::sync::Mutex<Vec<Timing>>>>,
    /// Counts up each time something moved between its parts, for whoever watches that it goes on.
    beat: Option<Arc<AtomicU64>>,
    /// Its state after each pump, for a person watching a run that stopped.
    watched: super::watch::Doing,
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        if let Some(report) = self.report.take() {
            let timings = self.timings();
            report
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend(timings);
        }
    }
}

impl core::fmt::Debug for Pipeline {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Pipeline")
            .field("edges", &self.edges)
            .finish_non_exhaustive()
    }
}

/// A limit of `holds` on `property`, as a number.
fn held_number(holds: &[Limit], property: &str) -> Option<u64> {
    holds
        .iter()
        .find(|limit| {
            limit.property == property
                && (limit.compare == compare::AT_MOST || limit.compare == compare::EXACTLY)
        })
        .and_then(|limit| u64::from_value(&limit.value).ok())
}

/// The option `text_track` of `open`, checked: what a run in this process and one in a worker refuse alike, the
/// worker's words being unable to tell a number from its text.
pub(super) fn text_track(open: &Open) -> Result<Option<u32>, ProviderError> {
    match open.options.get("text_track") {
        None => Ok(None),
        Some(_) if !open.edges.iter().any(|edge| edge == "split") => Err(
            cibucan::error::bad_value("`text_track` is for a run that begins with `split`"),
        ),
        Some(value) => u64::from_value(value)
            .ok()
            .and_then(|number| u32::try_from(number).ok())
            .map(Some)
            .ok_or_else(|| {
                cibucan::error::bad_value(
                    "`text_track` is a number, from 0 among the subtitle tracks",
                )
            }),
    }
}

impl Pipeline {
    /// The parts of `open`'s edges, in a line, waking `wake` when a part has something or room.
    ///
    /// # Errors
    ///
    /// Unsupported for an edge this build does not have.
    pub fn open(library: &Library, open: &Open, wake: Wake) -> Result<Pipeline, ProviderError> {
        let holds: Vec<Limit> = open.holds.iter().flatten().cloned().collect();
        let last = open.edges.last().map(String::as_str).unwrap_or_default();
        let global_header = ["join.", "join2."].iter().any(|prefix| {
            last.strip_prefix(prefix)
                .is_some_and(|essence| !essence.ends_with("mp2t"))
        }) || open
            .options
            .get("global_header")
            .and_then(|value| bool::from_value(value).ok())
            .unwrap_or(false);
        let asked = Asked {
            bit_rate: held_number(&holds, "bit_rate").or_else(|| {
                open.options
                    .get("bit_rate")
                    .and_then(|value| u64::from_value(value).ok())
            }),
            global_header,
            keyframe_ms: open
                .options
                .get("keyframe_ms")
                .and_then(|value| u64::from_value(value).ok())
                .and_then(|ms| u32::try_from(ms).ok())
                .unwrap_or(2000),
            b_frames: open
                .options
                .get("b_frames")
                .and_then(|value| u64::from_value(value).ok())
                .and_then(|count| u32::try_from(count).ok()),
            colour: Colour {
                matrix: text_option(open, "matrix"),
                range: text_option(open, "range"),
                primaries: text_option(open, "primaries"),
                transfer: text_option(open, "transfer"),
            },
            keyframes: None,
            rate_from_times: false,
            preset: None,
            low_latency: false,
            to_quality: false,
            language: None,
            one_sound: false,
        };
        let mut parts: Vec<Box<dyn Part>> = Vec::new();
        // The one subtitle track a split is to give, for `cues`.
        let text_track = text_track(open)?;
        for edge in &open.edges {
            parts.push(match text_track {
                Some(number) if edge == "split" => {
                    let reading = Reading {
                        tracks: Tracks::Text(number),
                        ..Reading::default()
                    };
                    Box::new(Split::with(Arc::clone(&wake), reading)?) as Box<dyn Part>
                }
                // Pictures that need one from before the first cannot be decoded right, and would be the first.
                _ if edge == "split" && last.starts_with(still::EDGE) => {
                    let reading = Reading {
                        shown: true,
                        ..Reading::default()
                    };
                    Box::new(Split::with(Arc::clone(&wake), reading)?) as Box<dyn Part>
                }
                _ if edge.strip_prefix(still::EDGE) == Some(still::JPEG) => {
                    Box::new(Still::new(Wanted::of(open)?))
                }
                _ => library.part(edge, &holds, &asked, Arc::clone(&wake))?,
            });
        }
        if parts.is_empty() {
            return Err(cibucan::error::bad_value("a run of no edges"));
        }
        let mut routes = Vec::new();
        for at in 1..parts.len() {
            routes.push(Route::between((at - 1, 0), (at, 0)));
        }
        let last = parts.len() - 1;
        let mut inputs: Vec<(usize, u32)> =
            (0..parts[0].inputs()).map(|input| (0, input)).collect();
        if last > 0 && parts[last].inputs() > 1 {
            if open.edges[0] == "split" {
                routes.push(Route::between((0, 1), (last, 1)));
            } else {
                inputs.push((last, 1));
            }
        }
        let mut pipeline = Pipeline {
            parts,
            routes,
            inputs,
            ready: Vec::new(),
            changed: Vec::new(),
            told: Vec::new(),
            seen: Vec::new(),
            said: Vec::new(),
            asks: Vec::new(),
            giving: None,
            failed: None,
            wake,
            taken: 0,
            given: 0,
            edges: open.edges.clone(),
            report: None,
            beat: None,
            watched: super::watch::doing(|| format!("a run of {:?}, opened", open.edges)),
        };
        for (at, described) in open.inputs.iter().enumerate() {
            if let Some(&(part, input)) = pipeline.inputs.get(at)
                && !described.description.is_empty()
            {
                pipeline.parts[part].described(input, &described.description)?;
            }
        }
        Ok(pipeline)
    }

    /// A run of `parts`, each named for a person, whose units go where `routes` say: from a part's output to an input
    /// of a later part. It takes nothing from outside; what the last part gives is its output.
    pub(crate) fn of_parts(
        parts: Vec<Box<dyn Part>>,
        names: Vec<String>,
        routes: &[(Place, Place)],
        wake: Wake,
    ) -> Pipeline {
        Pipeline {
            parts,
            routes: routes
                .iter()
                .map(|(from, to)| Route::between(*from, *to))
                .collect(),
            inputs: Vec::new(),
            ready: Vec::new(),
            changed: Vec::new(),
            told: Vec::new(),
            seen: Vec::new(),
            said: Vec::new(),
            asks: Vec::new(),
            giving: None,
            failed: None,
            wake,
            taken: 0,
            given: 0,
            watched: super::watch::doing(|| format!("a run of {names:?}, opened")),
            edges: names,
            report: None,
            beat: None,
        }
    }

    /// The next unit of its first output, when it has one now. It is given as soon as it is made: no more is done
    /// before than it takes.
    ///
    /// # Errors
    ///
    /// Why the run failed.
    pub(crate) fn next_unit(&mut self) -> Result<Option<Unit>, ProviderError> {
        self.pump_until(true)?;
        // Nobody of a run of parts feeds it from outside: what its parts ask is heard by them alone.
        self.asks.clear();
        let unit = self.ready.first_mut().and_then(VecDeque::pop_front);
        self.given += u64::from(unit.is_some());
        if unit.is_some() {
            self.changed[0] = false;
        }
        Ok(unit)
    }

    /// Whether its first output was given to its end.
    pub(crate) fn over(&self) -> bool {
        self.ready.first().is_none_or(VecDeque::is_empty) && self.parts[self.last()].ended(0)
    }

    /// Hands its timings to `report` when it is dropped.
    #[must_use]
    pub fn reporting(mut self, report: Arc<std::sync::Mutex<Vec<Timing>>>) -> Pipeline {
        self.report = Some(report);
        self
    }

    /// Counts in `beat` each time something moves between its parts.
    #[must_use]
    pub(crate) fn beating(mut self, beat: Arc<AtomicU64>) -> Pipeline {
        self.beat = Some(beat);
        self
    }

    /// Each part's [`Part::stand_in`]: its encoders give only the packets `gives` answers true for.
    #[cfg(test)]
    pub(crate) fn stand_in(&mut self, gives: fn(u64) -> bool) {
        for part in &mut self.parts {
            part.stand_in(gives);
        }
    }

    /// The timings of every part, by what each timed.
    pub fn timings(&self) -> Vec<Timing> {
        self.parts.iter().flat_map(|part| part.timings()).collect()
    }

    fn last(&self) -> usize {
        self.parts.len() - 1
    }

    /// Whether its first output has a unit to be taken.
    fn has_one(&self) -> bool {
        self.ready.first().is_some_and(|ready| !ready.is_empty())
    }

    /// Moves what can move between parts and into the run's outputs. Answers whether anything moved.
    fn pump(&mut self) -> Result<bool, ProviderError> {
        self.pump_until(false)
    }

    /// The same, but only until its first output has a unit, when `first` says so.
    fn pump_until(&mut self, first: bool) -> Result<bool, ProviderError> {
        if let Some(error) = &self.failed {
            return Err(ProviderError::new(error.status, error.message()));
        }
        if first && self.has_one() {
            return Ok(false);
        }
        let outcome = self.pump_inner(first);
        self.watched.set(|| self.state());
        if let Err(error) = &outcome {
            self.failed = Some(ProviderError::new(error.status, error.message()));
        }
        outcome
    }

    fn pump_inner(&mut self, first: bool) -> Result<bool, ProviderError> {
        let mut any = false;
        loop {
            for part in &self.parts {
                part.check()?;
            }
            let mut moved_now = false;
            for route in &mut self.routes {
                let (from, output) = route.from;
                let (to, input) = route.to;
                let edges = &self.edges;
                let _doing = super::watch::doing(|| format!("{} to {}", edges[from], edges[to]));
                let (head, tail) = self.parts.split_at_mut(to);
                let giver = &mut head[from];
                let taker = &mut tail[0];
                if !route.described {
                    if let Some(described) = giver.describe(output) {
                        taker.described(input, &described)?;
                        route.described = true;
                        route.seen = giver.changes(output);
                        moved_now = true;
                    } else if !route.ended && giver.ended(output) {
                        taker.end(input)?;
                        route.ended = true;
                        moved_now = true;
                    }
                    if !route.described {
                        continue;
                    }
                }
                loop {
                    let unit = match route.held.take() {
                        Some(unit) => unit,
                        None => {
                            // A change is told to the taker before the first unit read by it, as the runner does.
                            let changes = giver.changes(output);
                            let Some(unit) = giver.take(output)? else {
                                break;
                            };
                            if changes != route.seen {
                                route.seen = changes;
                                let described = giver.describe(output).ok_or_else(|| {
                                    cibucan::error::internal("a change without a description")
                                })?;
                                taker.described(input, &described)?;
                            }
                            unit
                        }
                    };
                    match taker.put(input, unit)? {
                        None => moved_now = true,
                        Some(back) => {
                            route.held = Some(back);
                            break;
                        }
                    }
                }
                if route.held.is_none() && !route.ended && giver.ended(output) {
                    taker.end(input)?;
                    route.ended = true;
                    moved_now = true;
                }
            }
            // A split's tracks that nothing in the run takes are given back as they come.
            let last = self.last();
            if last > 0 {
                let routed: Vec<u32> = self
                    .routes
                    .iter()
                    .filter(|route| route.from.0 == 0)
                    .map(|route| route.from.1)
                    .collect();
                for output in 0..self.parts[0].outputs() {
                    if routed.contains(&output) {
                        continue;
                    }
                    while let Some(unit) = self.parts[0].take(output)? {
                        drop(unit);
                        moved_now = true;
                    }
                }
            }
            // Asked to give what it holds: each part in turn, once what the parts before it gave has reached it.
            while let Some(at) = self.giving {
                if at >= self.parts.len() {
                    self.giving = None;
                    break;
                }
                let waiting = self.parts[..at].iter().any(|part| part.giving())
                    || self
                        .routes
                        .iter()
                        .any(|route| route.to.0 == at && route.held.is_some());
                if waiting {
                    break;
                }
                if self.parts[at].gives_held() {
                    self.parts[at].ask(0, cibucan::model::request::GIVE_HELD, &Value::null())?;
                    moved_now = true;
                }
                self.giving = Some(at + 1);
            }
            // What a part asks of what feeds it goes to the part before, and on, else out of the run.
            for at in 0..self.parts.len() {
                for ask in self.parts[at].asking() {
                    let known = (0..at)
                        .rev()
                        .any(|before| self.parts[before].ask(0, &ask.name, &ask.value).is_ok());
                    if !known {
                        self.asks.push(Ask { input: 0, ..ask });
                        (self.wake)();
                    }
                    moved_now = true;
                }
            }
            // What the last part gives waits in the run's outputs.
            let outputs = self.parts[last].outputs() as usize;
            while self.ready.len() < outputs {
                self.ready.push(VecDeque::with_capacity(READY));
                self.changed.push(false);
                self.told.push(false);
                self.seen.push(0);
                self.said.push(None);
            }
            let edges = &self.edges;
            let _doing = super::watch::doing(|| format!("{} out", edges[last]));
            for output in 0..outputs {
                if !self.told[output] && self.parts[last].describe(output as u32).is_some() {
                    self.told[output] = true;
                    self.changed[output] = true;
                    moved_now = true;
                }
                if !self.told[output] {
                    continue;
                }
                while self.ready[output].len() < READY {
                    // A change is told before the first unit read by it: once what came before has been pulled.
                    let changes = self.parts[last].changes(output as u32);
                    if changes != self.seen[output] {
                        if !self.ready[output].is_empty() || self.changed[output] {
                            break;
                        }
                        self.seen[output] = changes;
                        self.changed[output] = true;
                        moved_now = true;
                    }
                    match self.parts[last].take(output as u32)? {
                        Some(unit) => {
                            self.ready[output].push_back(unit);
                            moved_now = true;
                        }
                        None => break,
                    }
                }
            }
            if !moved_now {
                return Ok(any);
            }
            any = true;
            if let Some(beat) = &self.beat {
                beat.fetch_add(1, Ordering::Relaxed);
            }
            if first && self.has_one() {
                return Ok(any);
            }
        }
    }
}

impl Pipeline {
    /// What each part holds, each route and each output, for a person.
    fn state(&self) -> String {
        let mut said = format!("a run of {:?}:", self.edges);
        for (at, part) in self.parts.iter().enumerate() {
            let edge = self.edges.get(at).map_or("?", String::as_str);
            said.push_str(&format!(
                " [{edge}: {} ended {}]",
                part.state(),
                part.ended(0)
            ));
        }
        for route in &self.routes {
            said.push_str(&format!(
                " [{:?}->{:?} described {} held {} ended {}]",
                route.from,
                route.to,
                route.described,
                route.held.is_some(),
                route.ended
            ));
        }
        said.push_str(&format!(
            " ready {:?} giving {:?} failed {}",
            self.ready.iter().map(VecDeque::len).collect::<Vec<_>>(),
            self.giving,
            self.failed.is_some()
        ));
        said
    }

    fn asks_bit(&self) -> u64 {
        if self.asks.is_empty() { 0 } else { moved::ASKS }
    }
}

/// Text option `name` of `open`.
fn text_option(open: &Open, name: &str) -> Option<String> {
    open.options
        .get(name)
        .and_then(|value| String::from_value(value).ok())
}

impl Flow for Pipeline {
    fn poll(&mut self) -> u32 {
        if self.pump().is_err() {
            return readiness::OUTPUT;
        }
        let last = self.last();
        let mut bits = readiness::ROOM;
        if !self.asks.is_empty() {
            bits |= readiness::ASKS;
        }
        let mut all_ended = !self.ready.is_empty();
        for (output, ready) in self.ready.iter().enumerate() {
            let ended = ready.is_empty() && self.parts[last].ended(output as u32);
            if !ready.is_empty() || ended || self.changed[output] {
                bits |= readiness::OUTPUT;
            }
            if self.changed[output] {
                bits |= readiness::CHANGED;
            }
            all_ended &= ended;
        }
        if all_ended {
            bits |= readiness::ENDED;
        }
        bits
    }

    fn offer(&mut self, input: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError> {
        self.pump()?;
        let &(part, into) = self
            .inputs
            .get(input as usize)
            .ok_or_else(|| cibucan::error::not_found("no such input"))?;
        let mut count = 0u64;
        let mut full = 0;
        for at in 0..units.capacity() {
            let Some(unit) = units.take(at) else {
                continue;
            };
            match self.parts[part].put(into, unit) {
                Ok(None) => count += 1,
                Ok(Some(back)) => {
                    let _ = units.put_at(at, back);
                    full = moved::FULL;
                    break;
                }
                Err(error) => {
                    self.failed = Some(ProviderError::new(error.status, error.message()));
                    return Err(error);
                }
            }
        }
        self.taken += count;
        self.pump()?;
        Ok(count | full | self.asks_bit())
    }

    fn pull(&mut self, output: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError> {
        self.pump()?;
        let at = output as usize;
        let Some(ready) = self.ready.get_mut(at) else {
            return Ok(0);
        };
        let mut count = 0u64;
        for slot in 0..units.capacity() {
            if units.is_filled(slot) {
                continue;
            }
            let Some(unit) = ready.pop_front() else {
                break;
            };
            if let Err(unit) = units.put_at(slot, unit) {
                ready.push_front(unit);
                break;
            }
            count += 1;
        }
        self.given += count;
        let mut answer = count;
        if core::mem::take(&mut self.changed[at]) {
            answer |= moved::CHANGED;
            // Said now, before more is taken: the units just given are of the description of the last taken.
            let last = self.last();
            self.said[at] = self.parts[last].describe(output);
        }
        if self.ready[at].is_empty() && self.parts[self.last()].ended(output) {
            answer |= moved::ENDED;
        }
        if count > 0 {
            // Room was made: what waited behind it may move now.
            self.pump()?;
        }
        Ok(answer | self.asks_bit())
    }

    fn described(&mut self, input: u32, description: &Map) -> Result<(), ProviderError> {
        let &(part, into) = self
            .inputs
            .get(input as usize)
            .ok_or_else(|| cibucan::error::not_found("no such input"))?;
        self.parts[part].described(into, description)?;
        self.pump()?;
        Ok(())
    }

    fn hold(&mut self, output: u32, limit: Limit) -> Result<(), ProviderError> {
        let last = self.last();
        self.parts[last].hold(output, &limit)
    }

    fn ask(&mut self, output: u32, name: &str, value: &Value) -> Result<(), ProviderError> {
        if name == cibucan::model::request::GIVE_HELD {
            if !self.parts.iter().any(|part| part.gives_held()) {
                return Err(cibucan::error::unsupported(
                    "no part of this run holds units back",
                ));
            }
            self.giving = Some(0);
            self.pump()?;
            return Ok(());
        }
        // The last part first, then each before it: the first that knows the request answers it.
        let last = self.last();
        if self.parts[last].ask(output, name, value).is_ok() {
            return Ok(());
        }
        for at in (0..last).rev() {
            if self.parts[at].ask(0, name, value).is_ok() {
                return Ok(());
            }
        }
        Err(cibucan::error::unsupported(
            "no part of this run knows that request",
        ))
    }

    fn asking(&mut self) -> Vec<Ask> {
        core::mem::take(&mut self.asks)
    }

    fn end(&mut self, input: u32) -> Result<(), ProviderError> {
        let &(part, into) = self
            .inputs
            .get(input as usize)
            .ok_or_else(|| cibucan::error::not_found("no such input"))?;
        self.parts[part].end(into)?;
        self.pump()?;
        (self.wake)();
        Ok(())
    }

    fn outputs(&mut self) -> u32 {
        let _ = self.pump();
        u32::try_from(self.ready.len()).unwrap_or(u32::MAX)
    }

    fn describe(&mut self, output: u32) -> Result<Map, ProviderError> {
        if let Some(Some(said)) = self.said.get(output as usize) {
            return Ok(said.clone());
        }
        self.parts[self.last()]
            .describe(output)
            .ok_or_else(|| cibucan::error::not_found("that output is not described yet"))
    }

    fn progress(&mut self) -> Progress {
        Progress {
            taken: self.taken,
            given: self.given,
            ..Progress::default()
        }
    }

    fn cancel(&mut self) {
        self.ready.clear();
        for route in &mut self.routes {
            route.held = None;
        }
        // Dropping the parts gives back every unit they hold and stops a split's thread; an empty copy stands in
        // for the last, so the run still answers.
        self.routes.clear();
        self.inputs.clear();
        self.parts.clear();
        self.parts.push(Box::new(Download::new()));
        self.failed = Some(cibucan::error::gone("cancelled"));
    }
}

/// The parts this build makes for an edge's name.
pub(crate) fn part_of(
    library: &Library,
    edge: &str,
    holds: &[Limit],
    asked: &Asked,
    wake: Wake,
) -> Result<Box<dyn Part>, ProviderError> {
    let unknown = || cibucan::error::unsupported(&format!("no edge `{edge}` here"));
    if edge == "split" {
        return Ok(Box::new(Split::start(wake)?));
    }
    if edge == "cues" {
        return Ok(Box::new(Cues::new()));
    }
    if edge == "decode" || edge == "decode.sound" {
        return Ok(Box::new(Decode::new(None)));
    }
    if let Some(kind) = edge.strip_prefix("decode.") {
        let device = library
            .opened_device(kind)
            .map_err(|why| cibucan::error::gone(&why))?
            .ok_or_else(unknown)?;
        return Ok(Box::new(Decode::new(Some((device, kind.to_string())))));
    }
    if edge.starts_with("download.") {
        return Ok(Box::new(Download::new()));
    }
    if edge == "filter.picture" {
        return Ok(Box::new(Filter::new(
            true,
            holds.to_vec(),
            asked.colour.clone(),
        )));
    }
    if edge == "filter.sound" {
        return Ok(Box::new(Filter::new(
            false,
            holds.to_vec(),
            Colour::default(),
        )));
    }
    if let Some(name) = edge.strip_prefix("encode.") {
        let picture = library
            .encodes_pictures(name)
            .map_err(|why| cibucan::error::unsupported(&format!("no edge `{edge}` here: {why}")))?;
        let mut encode = Encode::new(name, picture, asked.clone());
        let device = library.device_for_encoder(name);
        if let Some(device) = device.map_err(|why| cibucan::error::gone(&why))? {
            encode = encode.on(device);
        }
        return Ok(Box::new(encode));
    }
    if let Some(essence) = edge.strip_prefix("join2.") {
        return Ok(Box::new(Join::new(essence, 2, wake)?));
    }
    if let Some(essence) = edge.strip_prefix("join.") {
        return Ok(Box::new(Join::new(essence, 1, wake)?));
    }
    Err(unknown())
}

#[cfg(test)]
mod tests {
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicU32, Ordering};

    use cibucan::unit::unit_of_vec;

    use super::*;

    /// A part with no end of units, each counted as it is made.
    struct Endless(Arc<AtomicU32>);

    impl Part for Endless {
        fn described(&mut self, _input: u32, _description: &Map) -> Result<(), ProviderError> {
            Ok(())
        }
        fn put(&mut self, _input: u32, unit: Unit) -> Result<Option<Unit>, ProviderError> {
            Ok(Some(unit))
        }
        fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
            Ok(())
        }
        fn take(&mut self, _output: u32) -> Result<Option<Unit>, ProviderError> {
            let made = self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Some(unit_of_vec(alloc::vec![made as u8])))
        }
        fn ended(&self, _output: u32) -> bool {
            false
        }
        fn describe(&self, _output: u32) -> Option<Map> {
            Some(Map::new())
        }
    }

    /// A part that hands units on, one at a time.
    struct HandsOn(Option<Unit>);

    impl Part for HandsOn {
        fn described(&mut self, _input: u32, _description: &Map) -> Result<(), ProviderError> {
            Ok(())
        }
        fn put(&mut self, _input: u32, unit: Unit) -> Result<Option<Unit>, ProviderError> {
            if self.0.is_some() {
                return Ok(Some(unit));
            }
            self.0 = Some(unit);
            Ok(None)
        }
        fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
            Ok(())
        }
        fn take(&mut self, _output: u32) -> Result<Option<Unit>, ProviderError> {
            Ok(self.0.take())
        }
        fn ended(&self, _output: u32) -> bool {
            false
        }
        fn describe(&self, _output: u32) -> Option<Map> {
            Some(Map::new())
        }
    }

    #[test]
    fn a_unit_is_given_before_more_is_made_than_it_takes() {
        let made = Arc::new(AtomicU32::new(0));
        let mut run = Pipeline::of_parts(
            alloc::vec![
                Box::new(Endless(Arc::clone(&made))),
                Box::new(HandsOn(None)),
            ],
            alloc::vec!["endless".to_string(), "hands on".to_string()],
            &[((0, 0), (1, 0))],
            Arc::new(|| {}),
        );
        for at in 0..100u32 {
            let unit = run.next_unit().expect("it runs").expect("a unit");
            assert_eq!(unit.bytes(0), Some(&[at as u8][..]));
            // One is in the hand of the part after it, one waits for its turn.
            let ahead = made.load(Ordering::SeqCst) - (at + 1);
            assert!(
                ahead <= 2,
                "{ahead} more were made before unit {at} was given"
            );
        }
    }
}
