#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use cibucan::guatiao::library::{Object, ProviderError};
use cibucan::guatiao::{FromValue, Map, Provider, Schema, ToValue};
use cibucan::kinds::{Run, Signal, Step, moved, readiness};
use cibucan::model::{Cost, Edge, Edges, Input, Limit, Open, Output, Progress};
use cibucan::unit::{Batch, Pool, Unit, flags};
use cibucan::{BYTES, Flow, into_run};

/// Lines of text: a line a unit, without its ending, in order on the `line` axis.
pub const LINES: &str = "text.lines";

/// The properties of a flow of lines.
pub mod property {
    /// The key every line of a flow split by key begins with. Text.
    pub const KEY: &str = "key";
    /// The byte that ends a line's key. A number.
    pub const SEPARATOR: &str = "separator";
}

/// The types of bytes read as lines.
pub const TYPES: [&str; 3] = ["text/plain", "text/csv", "text/tab-separated-values"];

/// How the text engine is set up.
#[derive(Debug, Clone, PartialEq, Eq, ToValue, FromValue, Schema)]
#[map(crate = ::cibucan::guatiao)]
pub struct TextConfig {
    /// The longest line, in bytes: a longer one fails the run, never cut.
    #[map(default = 65_536)]
    pub max_line: u32,
    /// Lines held by a run at once.
    #[map(default = 256)]
    pub room: u32,
    /// The most flows one split makes: one key more fails the run.
    #[map(default = 64)]
    pub max_keys: u32,
}

impl Default for TextConfig {
    fn default() -> TextConfig {
        TextConfig {
            max_line: 65_536,
            room: 256,
            max_keys: 64,
        }
    }
}

/// The text engine: bytes to lines, lines split by key into as many flows as there turn out to be keys, and lines
/// back to bytes.
#[derive(Debug, Default, Provider)]
#[provider(Step, crate = ::cibucan::guatiao, config = TextConfig, id = "cibucan_text", name = "Text")]
pub struct TextStep {
    config: TextConfig,
}

impl From<TextConfig> for TextStep {
    fn from(config: TextConfig) -> TextStep {
        TextStep { config }
    }
}

fn edge(name: &str, takes: Input, gives: Output) -> Edge {
    Edge {
        name: name.to_string(),
        takes: alloc::vec![takes],
        gives: alloc::vec![gives],
        cost: Cost {
            per_unit: 0.1,
            ..Cost::default()
        },
        streams: true,
        ..Edge::default()
    }
}

impl Step for TextStep {
    fn edges(&self) -> Result<Edges, ProviderError> {
        let split = Output {
            repeats: true,
            ..Output::of(LINES).keeping(0)
        };
        Ok(Edges {
            step: "Text".to_string(),
            edges: alloc::vec![
                edge(
                    "lines",
                    Input::of(BYTES).accepting(Limit::one_of(cibucan::model::bytes::TYPE, TYPES)),
                    Output::of(LINES).keeping(0),
                ),
                edge("split", Input::of(LINES), split),
                edge(
                    "join",
                    Input::of(LINES),
                    Output::of(BYTES)
                        .keeping(0)
                        .setting(cibucan::model::bytes::TYPE, "text/plain"),
                ),
            ],
            why: None,
        })
    }

    fn open(
        &self,
        open: Open,
        signal: Object<dyn Signal>,
    ) -> Result<Object<dyn Run>, ProviderError> {
        let [name] = &open.edges[..] else {
            return Err(cibucan::error::unsupported(
                "the text engine runs one edge at a time",
            ));
        };
        let [input] = &open.inputs[..] else {
            return Err(cibucan::error::bad_value("the text engine takes one flow"));
        };
        let how = match name.as_str() {
            "lines" => How::Lines,
            "split" => How::Split {
                separator: input
                    .description
                    .get(property::SEPARATOR)
                    .and_then(|value| u8::from_value(value).ok())
                    .unwrap_or(b','),
            },
            "join" => How::Join,
            other => {
                return Err(cibucan::error::unsupported(&alloc::format!(
                    "no edge `{other}`"
                )));
            }
        };
        let room = self.config.room.max(1) as usize;
        let line = self.config.max_line.max(1) as usize;
        let mut description = input.description.clone();
        if how == How::Join {
            description.set(cibucan::model::bytes::TYPE, "text/plain");
        }
        Ok(into_run(TextFlow {
            how,
            pool: Pool::new(room * 2 + 4, line),
            partial: Vec::with_capacity(line),
            max_line: line,
            max_keys: self.config.max_keys as usize,
            outputs: alloc::vec![Lane::new(room, description.clone())],
            base: description,
            ended: false,
            done: false,
            signal,
            progress: Progress::default(),
            changed: false,
            held: None,
        }))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum How {
    Lines,
    Split { separator: u8 },
    Join,
}

/// One output: its units and its description.
struct Lane {
    units: VecDeque<Unit>,
    description: Map,
    key: Vec<u8>,
    told: bool,
}

impl Lane {
    fn new(room: usize, description: Map) -> Lane {
        Lane {
            units: VecDeque::with_capacity(room),
            description,
            key: Vec::new(),
            told: false,
        }
    }
}

struct TextFlow {
    how: How,
    pool: Pool,
    partial: Vec<u8>,
    max_line: usize,
    max_keys: usize,
    outputs: Vec<Lane>,
    base: Map,
    ended: bool,
    done: bool,
    signal: Object<dyn Signal>,
    progress: Progress,
    changed: bool,
    /// The unit of input being made into lines, and how far.
    held: Option<(Unit, usize)>,
}

impl core::fmt::Debug for TextFlow {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TextFlow")
            .field("how", &self.how)
            .finish_non_exhaustive()
    }
}

impl TextFlow {
    /// A unit of the pool holding `bytes`.
    fn unit_of(&self, bytes: &[u8]) -> Result<Unit, ProviderError> {
        if bytes.len() > self.max_line {
            return Err(cibucan::error::bad_value(
                "a line is longer than this engine holds",
            ));
        }
        let mut unit = self
            .pool
            .take()
            .ok_or_else(|| cibucan::error::busy("every line buffer is out"))?;
        if let Some(room) = unit.bytes_mut(0) {
            room[..bytes.len()].copy_from_slice(bytes);
        }
        unit.set_len(0, bytes.len() as u64);
        unit.set_place(self.progress.given as i64, 1);
        unit.set_flags(flags::BEGINS);
        Ok(unit)
    }

    /// The lane a line goes to, made for a key not seen before.
    fn lane_for(&mut self, line: &[u8]) -> Result<usize, ProviderError> {
        let How::Split { separator } = self.how else {
            return Ok(0);
        };
        let key = line.split(|byte| *byte == separator).next().unwrap_or(&[]);
        if let Some(at) = self
            .outputs
            .iter()
            .position(|lane| lane.told && lane.key == key)
        {
            return Ok(at);
        }
        if !self.outputs[0].told {
            self.outputs[0].told = true;
            self.outputs[0].key = key.to_vec();
            self.outputs[0]
                .description
                .set(property::KEY, String::from_utf8_lossy(key).as_ref());
            self.changed = true;
            return Ok(0);
        }
        if self.outputs.len() >= self.max_keys {
            return Err(cibucan::error::bad_value(
                "more keys than this engine splits into",
            ));
        }
        let room = self.outputs[0].units.capacity();
        let mut lane = Lane::new(room, self.base.clone());
        lane.key = key.to_vec();
        lane.told = true;
        lane.description
            .set(property::KEY, String::from_utf8_lossy(key).as_ref());
        self.outputs.push(lane);
        self.changed = true;
        Ok(self.outputs.len() - 1)
    }

    fn push_line(&mut self, line: &[u8]) -> Result<(), ProviderError> {
        let at = self.lane_for(line)?;
        let unit = self.unit_of(line)?;
        self.outputs[at].units.push_back(unit);
        self.progress.given += 1;
        Ok(())
    }

    /// Whether the lane `at` and the pool have room for one more line.
    fn fits(&self, at: usize) -> bool {
        let lane = &self.outputs[at];
        lane.units.len() < lane.units.capacity() && self.pool.out() < self.pool.count()
    }

    /// Makes lines of the unit held, as far as there is room; answers whether it was used up.
    fn drain_held(&mut self) -> Result<bool, ProviderError> {
        let Some((unit, mut at)) = self.held.take() else {
            return Ok(true);
        };
        let bytes = unit
            .bytes(0)
            .ok_or_else(|| cibucan::error::unsupported("text is read from memory"))?;
        match self.how {
            How::Lines => {
                while let Some(end) = bytes[at..].iter().position(|byte| *byte == b'\n') {
                    if !self.fits(0) {
                        self.held = Some((unit, at));
                        return Ok(false);
                    }
                    let head = &bytes[at..at + end];
                    if self.partial.len() + head.len() > self.max_line {
                        return Err(cibucan::error::bad_value(
                            "a line is longer than this engine holds",
                        ));
                    }
                    self.partial.extend_from_slice(head);
                    if self.partial.last() == Some(&b'\r') {
                        self.partial.pop();
                    }
                    let line = core::mem::take(&mut self.partial);
                    let pushed = self.push_line(&line);
                    self.partial = line;
                    self.partial.clear();
                    pushed?;
                    at += end + 1;
                }
                let rest = &bytes[at..];
                if self.partial.len() + rest.len() > self.max_line {
                    return Err(cibucan::error::bad_value(
                        "a line is longer than this engine holds",
                    ));
                }
                self.partial.extend_from_slice(rest);
            }
            How::Split { .. } => {
                let lane = self.lane_for(bytes)?;
                if !self.fits(lane) {
                    self.held = Some((unit, at));
                    return Ok(false);
                }
                self.push_to(lane, bytes)?;
            }
            How::Join => {
                if !self.fits(0) {
                    self.held = Some((unit, at));
                    return Ok(false);
                }
                let mut out = self.unit_of(bytes)?;
                let len = bytes.len();
                if let Some(room) = out.bytes_mut(0)
                    && len < room.len()
                {
                    room[len] = b'\n';
                    out.set_len(0, len as u64 + 1);
                }
                self.outputs[0].units.push_back(out);
                self.progress.given += 1;
            }
        }
        Ok(true)
    }

    fn push_to(&mut self, lane: usize, line: &[u8]) -> Result<(), ProviderError> {
        let unit = self.unit_of(line)?;
        self.outputs[lane].units.push_back(unit);
        self.progress.given += 1;
        Ok(())
    }

    /// Ends the run once the input ended and nothing is held.
    fn settle(&mut self) -> Result<(), ProviderError> {
        if self.ended && !self.done && self.held.is_none() {
            if self.how == How::Lines && !self.partial.is_empty() {
                if !self.fits(0) {
                    return Ok(());
                }
                let line = core::mem::take(&mut self.partial);
                self.push_line(&line)?;
            }
            self.done = true;
            self.signal.wake();
        }
        Ok(())
    }
}

impl Flow for TextFlow {
    fn poll(&mut self) -> u32 {
        let mut bits = 0;
        if self.outputs.iter().any(|lane| !lane.units.is_empty()) || self.done {
            bits |= readiness::OUTPUT;
        }
        if self.held.is_none() && !self.ended {
            bits |= readiness::ROOM;
        }
        if self.changed {
            bits |= readiness::CHANGED;
        }
        if self.done && self.outputs.iter().all(|lane| lane.units.is_empty()) {
            bits |= readiness::ENDED;
        }
        bits
    }

    fn offer(&mut self, _input: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError> {
        let mut count = 0u64;
        for at in 0..units.capacity() {
            if self.held.is_some() {
                break;
            }
            let Some(unit) = units.take(at) else { break };
            self.held = Some((unit, 0));
            count += 1;
            self.drain_held()?;
        }
        self.progress.taken += count;
        if count > 0 {
            self.signal.wake();
        }
        Ok(count | if self.held.is_some() { moved::FULL } else { 0 })
    }

    fn pull(&mut self, output: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError> {
        let lane = self
            .outputs
            .get_mut(output as usize)
            .ok_or_else(|| cibucan::error::not_found("no such output"))?;
        let mut count = 0u64;
        for at in 0..units.capacity() {
            if units.is_filled(at) {
                continue;
            }
            let Some(unit) = lane.units.pop_front() else {
                break;
            };
            if let Err(unit) = units.put_at(at, unit) {
                lane.units.push_front(unit);
                break;
            }
            count += 1;
        }
        if count > 0 {
            if self.held.is_some() && self.drain_held()? {
                self.signal.wake();
            }
            self.settle()?;
            self.signal.wake();
        }
        let lane = &self.outputs[output as usize];
        let mut answer = count;
        if self.done && lane.units.is_empty() {
            answer |= moved::ENDED;
        }
        Ok(answer)
    }

    fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
        self.ended = true;
        self.settle()?;
        self.signal.wake();
        Ok(())
    }

    fn outputs(&mut self) -> u32 {
        self.outputs.len() as u32
    }

    fn describe(&mut self, output: u32) -> Result<Map, ProviderError> {
        self.changed = false;
        self.outputs
            .get(output as usize)
            .map(|lane| lane.description.clone())
            .ok_or_else(|| cibucan::error::not_found("no such output"))
    }

    fn progress(&mut self) -> Progress {
        self.progress.clone()
    }

    fn cancel(&mut self) {
        for lane in &mut self.outputs {
            lane.units.clear();
        }
        self.held = None;
        self.done = true;
        self.ended = true;
    }
}

#[cfg(test)]
mod tests;
