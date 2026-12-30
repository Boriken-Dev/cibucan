//! FFmpeg as steps on its libraries: split a container into its tracks' packets, decode them (in memory, or on a
//! device that proved it can), filter pictures and sound, encode, and join packets into a container. The libraries'
//! reference-counted packets and frames are the units: a unit holds a reference, a share is another, and nothing is
//! copied on the way except where a picture leaves its device.
//!
//! What is offered is asked of the libraries this process loaded, at run time: a device or a hardware encoder is
//! offered only after it encoded or decoded a few pictures here, and FFmpeg's own encoders as the build lists them,
//! each proved when first asked for ([`Library::edges`]; [`Library::found`] proves everything). Every edge joins with
//! the engine's other edges (`joins = "ffmpeg"`), so neighbours the planner hands over as one stage run as one
//! [`Pipeline`].

mod apart;
mod colour;
pub(crate) mod conversion;
mod frames;
mod parts;
mod pipeline;
pub(crate) mod prove;
pub(crate) mod rules;
pub mod sample;
mod sets;
mod still;
mod subtitles;
#[cfg(test)]
mod tests;
mod watch;
mod worker;

use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::time::Duration;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};

use cibucan::guatiao::Map;
use cibucan::guatiao::library::{Object, ProviderError};
use cibucan::model::{Cost, Edge, Edges, Input, Limit, Need, Open, Output, compare, need};
use cibucan::unit::Unit;
use cibucan::{BYTES, into_run};
use cibucan_media::formats::medium;
use cibucan_media::forms::{CUES, PACKETS, PICTURE, PictureDescription, SAMPLES, TimeBase, layout};
use ffmpeg::{encoder, format, frame};
use ffmpeg_next as ffmpeg;

pub use parts::{
    CONTAINERS, FFMPEG_SURFACE, Timing, Wake, picture_property, sound_property, surface_of,
};
pub use pipeline::Pipeline;
pub use prove::{DEADLINE, PROVE, work_proof};
#[doc(hidden)]
pub use watch::{Doing, doing};
pub use worker::{FAILED, FINISHED, QUIET, WORDS, WorkerFlow, words_of, work_steps};

use crate::hardware::{Api, Hardware};
use crate::kept::Kept;
use crate::library::Said;
use crate::raw;
use parts::{Asked, Decode, Encode, Part};
use prove::{Candidate, Proof};

/// The group every edge of the engine joins in.
pub const JOINS: &str = "ffmpeg";

/// The property of a packet flow its encoders obey: bits a second.
pub const BIT_RATE: &str = "bit_rate";

/// Codecs of pictures this engine decodes when the libraries have a decoder, by FFmpeg's names.
const PICTURE_CODECS: [&str; 7] = ["h264", "hevc", "av1", "vp9", "vp8", "mpeg2video", "mpeg4"];
/// Codecs of sound it decodes when the libraries have a decoder.
const SOUND_CODECS: [&str; 8] = ["aac", "mp3", "opus", "ac3", "eac3", "flac", "vorbis", "mp2"];

/// Encoders tried, best first within a codec: GPL ones are used when a build has them, never assumed.
const PICTURE_ENCODERS: [&str; 24] = [
    "libx264",
    "h264_nvenc",
    "h264_qsv",
    "h264_vaapi",
    "h264_videotoolbox",
    "h264_amf",
    "h264_mf",
    "h264_mediacodec",
    "h264_vulkan",
    "libopenh264",
    "libx265",
    "hevc_nvenc",
    "hevc_qsv",
    "hevc_vaapi",
    "hevc_videotoolbox",
    "hevc_mf",
    "libkvazaar",
    "libsvtav1",
    "av1_nvenc",
    "av1_qsv",
    "av1_mf",
    "librav1e",
    "mpeg2video",
    "mpeg4",
];
const SOUND_ENCODERS: [&str; 6] = ["aac", "aac_mf", "libmp3lame", "libopus", "ac3", "flac"];

/// Devices tried, by the libraries' names: each behind the same shape, offered only after a proof that runs it.
pub const DEVICES: [&str; 8] = [
    "d3d11va",
    "cuda",
    "vaapi",
    "qsv",
    "videotoolbox",
    "d3d12va",
    "mediacodec",
    "vulkan",
];

/// An encoder that proved itself.
#[derive(Debug, Clone)]
pub struct Proven {
    /// The libraries' name for it.
    pub name: String,
    /// What it writes, by FFmpeg's name.
    pub codec: String,
    /// Whether it encodes pictures (else sound).
    pub picture: bool,
    /// Whether it runs on a device of its own (the system's or a vendor's) rather than the processor.
    pub hardware: bool,
    /// The surface kinds it takes pictures on, without a copy.
    pub surfaces: Vec<String>,
}

/// Opens a device of a kind in this process: the one named, or the libraries' own choice.
type Opener = fn(&str, Option<&str>) -> Result<raw::Device, String>;

/// The run's option a whole chain's worker is told the host's named device by, as its id.
pub(crate) const DEVICE_OPTION: &str = "device_node";

/// A device that proved it decodes. It is opened in this process when a step here first uses it, once, under the
/// proofs' deadline on a thread of its own: proved in the worker, it may still block here as a proof could.
#[derive(Debug)]
pub struct DeviceFound {
    /// The libraries' name for its kind: `d3d11va`.
    pub kind: String,
    /// The surface kind its pictures are on: `d3d11`.
    pub surface: String,
    /// The codecs it decoded here, by FFmpeg's names.
    pub decodes: Vec<String>,
    /// Which one of its kind, when one was named.
    which: Option<String>,
    device: OnceLock<Result<Arc<raw::Device>, String>>,
    open: Opener,
}

impl DeviceFound {
    fn new(kind: &str, which: Option<String>, decodes: Vec<String>) -> DeviceFound {
        DeviceFound {
            kind: kind.to_string(),
            surface: surface_of(kind),
            decodes,
            which,
            device: OnceLock::new(),
            open: raw::Device::open,
        }
    }

    /// Whether it was opened in this process.
    pub fn opened(&self) -> bool {
        self.device.get().is_some_and(Result::is_ok)
    }

    /// The device, opened on first call within `deadline`; why it did not open, kept.
    fn opening(&self, deadline: Duration) -> Result<Arc<raw::Device>, String> {
        self.device
            .get_or_init(|| open_within(self.open, &self.kind, self.which.clone(), deadline))
            .clone()
    }
}

/// Opens a device of `kind` with `open` on a thread of its own, waiting `deadline` for it: one that does not answer
/// is left behind on its thread, holding what it held.
fn open_within(
    open: Opener,
    kind: &str,
    which: Option<String>,
    deadline: Duration,
) -> Result<Arc<raw::Device>, String> {
    let (said, heard) = std::sync::mpsc::channel();
    let named = kind.to_string();
    std::thread::Builder::new()
        .name("cibucan FFmpeg device".to_string())
        .spawn(move || {
            let _doing = watch::doing(|| format!("opening the device `{named}`"));
            let _ = said.send(open(&named, which.as_deref()));
        })
        .map_err(|why| format!("the device `{kind}` could not be opened: {why}"))?;
    match heard.recv_timeout(deadline) {
        Ok(Ok(device)) => Ok(Arc::new(device)),
        Ok(Err(why)) => Err(format!("the device `{kind}` did not open: {why}")),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "the device `{kind}` did not open in {} s, and is not used",
            deadline.as_secs_f64()
        )),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err(format!("the device `{kind}` ended without opening"))
        }
    }
}

/// What this build and this machine have.
#[derive(Debug, Default)]
pub struct Found {
    /// Codecs with a decoder.
    pub decodes: Vec<String>,
    /// Encoders that encoded here.
    pub encoders: Vec<Proven>,
    /// Devices that decoded here.
    pub devices: Vec<DeviceFound>,
    /// Containers it writes, by the essence of their type.
    pub writes: Vec<String>,
    /// What was tried and did not work, for a person: a candidate that did not answer in its deadline says so.
    pub failed: Vec<String>,
}

/// What was found, or why the libraries could not be started.
type Finding = Arc<Result<Found, String>>;

/// A candidate's proof is the one of who made it: the worker, or this process when `None`.
type ProofBy = (Option<PathBuf>, Candidate);

/// What a finding is of.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FindingOf {
    /// Whether FFmpeg's own encoders were proved.
    proved: bool,
    named: Option<String>,
    worker: Option<PathBuf>,
    here: bool,
}

/// What was learned, each thing once: each candidate's proof, and what they come to, with why when something could
/// not be asked. Two who ask at once cause one proof.
#[derive(Debug, Default)]
struct Known {
    proofs: Kept<ProofBy, Proof>,
    finds: Kept<FindingOf, (Finding, Option<String>)>,
}

/// What did not work of what a finding tried.
#[derive(Debug, Default)]
struct Refusals {
    said: Vec<String>,
    /// Why, when something could not be asked: what was found is then not all, and is not kept.
    unasked: Option<String>,
}

impl Refusals {
    fn take(&mut self, what: &str, proof: Proof) {
        let why = match proof {
            Proof::Yes => return,
            Proof::No(why) => why,
            Proof::Unasked(why) => {
                self.unasked.get_or_insert_with(|| why.clone());
                why
            }
        };
        self.said.push(format!("{what}: {why}"));
    }
}

/// The process's.
static KNOWN: LazyLock<Arc<Known>> = LazyLock::new(Arc::default);

/// Where candidates are proved.
#[derive(Debug, Clone, Default)]
enum Prover {
    /// In the worker program installed beside the running one, when there is one; else on threads.
    #[default]
    Beside,
    /// In this worker program.
    Worker(PathBuf),
    /// On threads of this process.
    Threads,
}

/// The engine's steps on its libraries. What they learned is the process's, each proof made once by each worker that
/// is asked for it, unless the library was made to prove for itself ([`Library::proving`]) or to trust a host's edges ([`Library::for_edges`]).
#[derive(Debug, Default)]
pub struct Library {
    own: Option<Arc<Known>>,
    prover: Prover,
    /// Whether FFmpeg's own encoders on the processor are proved in this process though there is a worker.
    here: bool,
    /// The device the host named: what runs on its kind is that one.
    named: Option<Hardware>,
    deadline: Option<Duration>,
    /// Everything, proved.
    all: OnceLock<Finding>,
    /// The same with FFmpeg's own encoders as the build lists them.
    listed: OnceLock<Finding>,
    /// The device named, opened in this process for an encoder.
    opened: OnceLock<Result<Arc<raw::Device>, String>>,
    /// A test's candidates proved apart in place of the build's.
    #[cfg(test)]
    apart: Option<Vec<Candidate>>,
}

/// Whether the libraries this process loaded have the encoder of this name.
pub(crate) fn has_encoder(name: &str) -> bool {
    started().is_ok() && encoder::find_by_name(name).is_some()
}

/// Whether they have the decoder of this name.
pub(crate) fn has_decoder(name: &str) -> bool {
    started().is_ok() && ffmpeg::decoder::find_by_name(name).is_some()
}

/// The version of the libraries that read and write containers, and the licence they say they have.
pub(crate) fn build() -> (u32, &'static str) {
    (format::version(), ffmpeg::util::license())
}

/// Sets how much the libraries say on standard error, for the whole process.
pub(crate) fn say(said: Said) {
    if started().is_ok() {
        ffmpeg::log::set_level(match said {
            Said::Errors => ffmpeg::log::Level::Error,
            Said::Nothing => ffmpeg::log::Level::Fatal,
        });
    }
}

pub(crate) fn started() -> Result<(), String> {
    static STARTED: OnceLock<Result<(), String>> = OnceLock::new();
    STARTED
        .get_or_init(|| {
            ffmpeg::init()
                .map_err(|why| format!("FFmpeg's libraries could not be started: {why}"))?;
            ffmpeg::util::log::set_level(ffmpeg::util::log::Level::Error);
            Ok(())
        })
        .clone()
}

/// A still test picture, `at` of a moving one: a gradient that moves, in three planes.
fn test_picture(width: u32, height: u32, at: i64) -> Option<Unit> {
    let mut picture = frame::Video::new(format::Pixel::YUV420P, width, height);
    for plane in 0..3 {
        let stride = picture.stride(plane);
        let rows = if plane == 0 {
            height
        } else {
            height.div_ceil(2)
        } as usize;
        let data = picture.data_mut(plane);
        for y in 0..rows {
            for x in 0..stride {
                data[y * stride + x] = if plane == 0 {
                    ((x + y) as i64 + at * 4) as u8
                } else {
                    128
                };
            }
        }
    }
    picture.set_pts(Some(at));
    raw::picture_unit(&mut picture)
}

/// The description of [`test_picture`]s: 25 a second.
fn test_description(width: u32, height: u32) -> Map {
    PictureDescription {
        width,
        height,
        layout: layout::YUV420P.to_string(),
        frame_rate: Some(25_000),
        interlaced: Some(false),
        surface: None,
        time_base: Some(TimeBase::of(1, 25)),
        detail: None,
        ..PictureDescription::default()
    }
    .to_map()
}

/// Runs `part` over `units` to its end; answers what it gave and its description.
fn run_part(
    part: &mut dyn Part,
    description: &Map,
    units: Vec<Unit>,
) -> Result<(Vec<Unit>, Option<Map>), String> {
    part.described(0, description)
        .map_err(|why| why.message().to_string())?;
    let mut given = Vec::new();
    for unit in units {
        let mut unit = Some(unit);
        let mut tries = 0;
        while let Some(held) = unit.take() {
            if let Some(back) = part.put(0, held).map_err(|why| why.message().to_string())? {
                unit = Some(back);
                tries += 1;
                if tries > 1000 {
                    return Err("it stopped taking".to_string());
                }
            }
            while let Some(made) = part.take(0).map_err(|why| why.message().to_string())? {
                given.push(made);
            }
        }
    }
    part.end(0).map_err(|why| why.message().to_string())?;
    let mut rounds = 0;
    while !part.ended(0) {
        match part.take(0).map_err(|why| why.message().to_string())? {
            Some(made) => given.push(made),
            None => {
                rounds += 1;
                if rounds > 10_000 {
                    return Err("it never ended".to_string());
                }
                std::thread::yield_now();
            }
        }
    }
    Ok((given, part.describe(0)))
}

fn hardware_encoder(name: &str) -> bool {
    !(name.starts_with("lib") || matches!(name, "mpeg2video" | "mpeg4" | "aac" | "ac3" | "flac"))
}

/// Whether a run of `edges` has a part on a device: a decoder or encoder of a device's, or a copy off one.
pub fn on_a_device(edges: &[String]) -> bool {
    edges.iter().any(|edge| {
        edge.starts_with("download.")
            || edge
                .strip_prefix("decode.")
                .is_some_and(|kind| kind != "sound")
            || edge.strip_prefix("encode.").is_some_and(hardware_encoder)
    })
}

/// Whether `open` is a whole chain, from a container's bytes to a container's, or to one still: a worker runs it, and
/// bytes cross both ways.
pub fn whole(open: &Open) -> bool {
    open.edges.first().map(String::as_str) == Some("split")
        && open
            .edges
            .last()
            .is_some_and(|last| last.starts_with("join") || last.starts_with(still::EDGE))
}

/// Whether `open` reads a subtitle track out of a container, `split` to `cues`: a worker runs it too, and its
/// screens cross back in frames.
pub fn cued(open: &Open) -> bool {
    open.edges.first().map(String::as_str) == Some("split")
        && open.edges.last().map(String::as_str) == Some("cues")
}

impl Library {
    /// A library that takes `edges` as already proven by whoever chose them, and opens only the devices they name:
    /// what the worker program uses, since proving everything again for each chain costs seconds.
    ///
    /// # Errors
    ///
    /// Why the libraries could not be started, or a device an edge names could not be opened.
    pub fn for_edges(edges: &[String]) -> Result<Self, String> {
        Library::for_edges_on(edges, None)
    }

    /// [`Library::for_edges`] where the host named a device.
    pub(crate) fn for_edges_on(edges: &[String], named: Option<Hardware>) -> Result<Self, String> {
        started()?;
        let library = Library {
            named,
            ..Library::default()
        };
        let mut found = listing();
        for edge in edges {
            if let Some(name) = edge.strip_prefix("encode.") {
                let codec = encoder::find_by_name(name)
                    .ok_or_else(|| format!("no encoder `{name}` here"))?;
                found.encoders.push(Proven {
                    name: name.to_string(),
                    codec: codec.id().name().to_string(),
                    picture: codec.id().medium() == ffmpeg::media::Type::Video,
                    hardware: hardware_encoder(name),
                    surfaces: Vec::new(),
                });
            } else if let Some(kind) = edge.strip_prefix("decode.").filter(|kind| *kind != "sound")
            {
                // The worker's own process: a device that blocks here blocks the worker, which its host ends.
                let which = library.which_of_kind(kind);
                let opened = raw::Device::open(kind, which.as_deref()).map(Arc::new);
                opened.clone()?;
                let device = DeviceFound::new(kind, which, Vec::new());
                let _ = device.device.set(opened);
                found.devices.push(device);
            }
        }
        let _ = library.all.set(Arc::new(Ok(found)));
        Ok(library)
    }

    /// The process's library, whose candidates are proved in `worker` when one is given, else as
    /// [`Library::default`] does: in the worker beside the running program, or on threads. What one library of the
    /// process learned is every library's whose proofs the same worker makes.
    pub fn with_worker(worker: Option<PathBuf>) -> Self {
        Self {
            prover: worker.map_or(Prover::Beside, Prover::Worker),
            ..Self::default()
        }
    }

    /// A library that finds for itself, not the process's: each candidate proved in `worker`, or on a thread of its
    /// own when `None`, within `deadline`.
    pub fn proving(worker: Option<PathBuf>, deadline: Duration) -> Self {
        Self {
            own: Some(Arc::default()),
            prover: worker.map_or(Prover::Threads, Prover::Worker),
            deadline: Some(deadline),
            ..Self::default()
        }
    }

    /// The same, proving FFmpeg's own encoders in this process: where the host chose to convert in it.
    #[must_use]
    pub(crate) fn in_this_process(mut self) -> Self {
        self.here = true;
        self
    }

    /// The same, where the host named `device`.
    #[must_use]
    pub(crate) fn naming(mut self, device: Option<Hardware>) -> Self {
        self.named = device;
        self
    }

    /// Everything this build and machine have: each candidate proved, on first call, and kept. FFmpeg's own encoders
    /// included, which takes the longest; [`Library::edges`] does not wait for them.
    ///
    /// # Errors
    ///
    /// Why the libraries could not be started, or why something could not be asked (the worker does not run, no
    /// process or thread could be started): nothing is kept then, and the next call asks again.
    pub fn found(&self) -> Result<&Found, String> {
        let finding = match self.all.get() {
            Some(finding) => finding,
            None => {
                if let Some(why) = self.without_a_worker() {
                    return Err(why);
                }
                let finding = self.finding(true)?;
                self.all.get_or_init(|| finding)
            }
        };
        finding.as_ref().as_ref().map_err(Clone::clone)
    }

    /// Everything when it was already found; else the devices and hardware encoders proved, and FFmpeg's own
    /// encoders as the build lists them.
    fn listed(&self) -> Result<&Found, String> {
        let finding = match self.all.get().or_else(|| self.listed.get()) {
            Some(finding) => finding,
            None => {
                if let Some(why) = self.without_a_worker() {
                    return Err(why);
                }
                let finding = self.finding(false)?;
                self.listed.get_or_init(|| finding)
            }
        };
        finding.as_ref().as_ref().map_err(Clone::clone)
    }

    /// Why the worker everything is proved in does not run, when that is where it is proved and it does not: said,
    /// and not taken for a machine that has nothing. Nothing of it is kept.
    fn without_a_worker(&self) -> Option<String> {
        let worker = self.prover().filter(|_| !self.here)?;
        prove::trouble_of(&worker, self.deadline.unwrap_or(DEADLINE))
    }

    /// What this library finds, or why something of it could not be asked.
    fn finding(&self, proved: bool) -> Result<Finding, String> {
        let of = FindingOf {
            proved,
            named: self.named.as_ref().map(Hardware::id),
            worker: self.prover(),
            here: self.here,
        };
        let make = || match started() {
            Ok(()) => {
                let (found, unasked) = find(self, proved);
                (Arc::new(Ok(found)), unasked)
            }
            Err(why) => (Arc::new(Err(why)), None),
        };
        let (finding, unasked) = self
            .known()
            .finds
            .get_unless(&of, make, |(_, unasked)| unasked.is_some());
        match unasked {
            Some(why) => Err(why),
            None => Ok(finding),
        }
    }

    fn known(&self) -> &Known {
        self.own.as_deref().unwrap_or_else(|| &KNOWN)
    }

    /// The worker candidates are proved in, if any.
    fn prover(&self) -> Option<PathBuf> {
        match &self.prover {
            Prover::Beside => crate::installed::worker(),
            Prover::Worker(worker) => Some(worker.clone()),
            Prover::Threads => None,
        }
    }

    /// Each candidate's proof, in their order: those not yet made are made now, side by side where they share no
    /// device, and no other.
    pub(crate) fn proofs(&self, candidates: &[Candidate]) -> Vec<Proof> {
        let known = self.known();
        let deadline = self.deadline.unwrap_or(DEADLINE);
        let worker = self.prover();
        // FFmpeg's own encoders in this process are proved one at a time: together they hold the most memory.
        let here = |candidate: &Candidate| self.proved_here(candidate, worker.as_deref());
        let key = |candidate: &Candidate| self.proof_by(candidate, worker.as_deref());
        let one = |candidate: &Candidate| {
            let worker = worker.as_deref().filter(|_| !here(candidate));
            known.proofs.get_unless(
                &key(candidate),
                || prove::prove(candidate, worker, deadline),
                |proof| matches!(proof, Proof::Unasked(_)),
            )
        };
        let (alone, together): (Vec<Candidate>, Vec<Candidate>) = candidates
            .iter()
            .filter(|candidate| known.proofs.peek(&key(candidate)).is_none())
            .cloned()
            .partition(&here);
        let mut made: Vec<(Candidate, Proof)> = alone
            .into_iter()
            .map(|candidate| {
                let proof = one(&candidate);
                (candidate, proof)
            })
            .collect();
        let proofs = prove::beside(&together, one);
        made.extend(together.into_iter().zip(proofs));
        candidates
            .iter()
            .map(|candidate| {
                made.iter()
                    .find(|(proved, _)| proved == candidate)
                    .map(|(_, proof)| proof.clone())
                    .or_else(|| known.proofs.peek(&key(candidate)))
                    .unwrap_or_else(|| one(candidate))
            })
            .collect()
    }

    /// Whether `candidate` is proved in this process, where the worker is `worker`.
    fn proved_here(&self, candidate: &Candidate, worker: Option<&Path>) -> bool {
        matches!(candidate, Candidate::Encodes { name, .. } if !hardware_encoder(name))
            && (self.here || worker.is_none())
    }

    fn proof_by(&self, candidate: &Candidate, worker: Option<&Path>) -> ProofBy {
        let by = worker.filter(|_| !self.proved_here(candidate, worker));
        (by.map(Path::to_path_buf), candidate.clone())
    }

    /// The proof of `candidate` as this library has it made, when it is made already.
    fn proof_made(&self, candidate: &Candidate) -> Option<Proof> {
        let key = self.proof_by(candidate, self.prover().as_deref());
        self.known().proofs.peek(&key)
    }

    /// Whether `candidate`'s proof is made already.
    pub(crate) fn proved(&self, candidate: &Candidate) -> bool {
        self.proof_made(candidate).is_some()
    }

    /// Forgets a proof, so it is made again when next asked for.
    pub(crate) fn forget(&self, candidate: &Candidate) {
        let key = self.proof_by(candidate, self.prover().as_deref());
        self.known().proofs.forget(&key);
    }

    /// The device of `api`'s kind the host named, if it did.
    fn which_of(&self, api: Api) -> Option<String> {
        let named = self.named.as_ref().filter(|named| named.api == api)?;
        named.device.clone()
    }

    fn which_of_kind(&self, kind: &str) -> Option<String> {
        let named = self.named.as_ref()?;
        (named.api.hwaccel() == kind)
            .then(|| named.device.clone())
            .flatten()
    }

    fn which_of_encoder(&self, name: &str) -> Option<String> {
        Api::of_encoder(name).and_then(|api| self.which_of(api))
    }

    /// The proof that the encoder `name` encodes.
    fn proof_of(&self, name: &str, picture: bool) -> Candidate {
        Candidate::Encodes {
            name: name.to_string(),
            picture,
            which: self.which_of_encoder(name),
        }
    }

    /// The device of `kind` that proved itself, opened on first use: `None` when none did or it did not open.
    #[cfg(test)]
    pub(crate) fn device(&self, kind: &str) -> Option<Arc<raw::Device>> {
        self.opened_device(kind).ok().flatten()
    }

    /// The device of `kind` that proved itself, opened on first use within the proofs' deadline: `None` when none
    /// proved itself, and why when it did not open.
    pub(crate) fn opened_device(&self, kind: &str) -> Result<Option<Arc<raw::Device>>, String> {
        let deadline = self.deadline.unwrap_or(DEADLINE);
        let found = self.listed()?;
        found
            .devices
            .iter()
            .find(|found| found.kind == kind)
            .map(|found| found.opening(deadline))
            .transpose()
    }

    /// The device the host named for the encoder `name`, opened for it on first use: `None` when the libraries
    /// choose.
    pub(crate) fn device_for_encoder(
        &self,
        name: &str,
    ) -> Result<Option<Arc<raw::Device>>, String> {
        let Some(which) = self.which_of_encoder(name) else {
            return Ok(None);
        };
        let Some(api) = Api::of_encoder(name) else {
            return Ok(None);
        };
        let deadline = self.deadline.unwrap_or(DEADLINE);
        self.opened
            .get_or_init(|| open_within(raw::Device::open, api.hwaccel(), Some(which), deadline))
            .clone()
            .map(Some)
    }

    /// Whether the device of `kind` that `which` names decodes `family`: one stream of it proved, and no other. Where
    /// the family is not said, or nothing here makes a stream of it, whether the device decodes anything.
    pub(crate) fn device_decodes(
        &self,
        kind: &str,
        which: Option<&str>,
        family: Option<&str>,
    ) -> bool {
        if started().is_err() {
            return false;
        }
        let mut makers = makers();
        let family = family.filter(|family| makers.iter().any(|(have, _)| have == family));
        if let Some(all) = self.all.get()
            && which == self.which_of_kind(kind).as_deref()
        {
            return all.as_ref().as_ref().is_ok_and(|all| {
                all.devices.iter().any(|device| {
                    device.kind == kind
                        && family
                            .is_none_or(|family| device.decodes.iter().any(|have| have == family))
                })
            });
        }
        makers.retain(|(have, _)| family.is_none_or(|family| family == *have));
        let on = [(kind, which.map(str::to_string))];
        let decodes = decoding(self, &mut Refusals::default(), &makers, &on);
        decodes.iter().any(|families| !families.is_empty())
    }

    /// Whether the encoder `name` works here, proved now when it never was: whether it encodes pictures, or why
    /// not.
    pub(crate) fn encodes_pictures(&self, name: &str) -> Result<bool, String> {
        if let Some(all) = self.all.get() {
            let found = all.as_ref().as_ref().map_err(Clone::clone)?;
            return found
                .encoders
                .iter()
                .find(|proven| proven.name == name)
                .map(|proven| proven.picture)
                .ok_or_else(|| {
                    let why = found.failed.iter().find(|why| why.contains(name));
                    why.cloned()
                        .unwrap_or_else(|| format!("no encoder `{name}` here"))
                });
        }
        started()?;
        let picture = PICTURE_ENCODERS.contains(&name);
        let known = picture || SOUND_ENCODERS.contains(&name);
        if !known || encoder::find_by_name(name).is_none() {
            return Err(format!("no encoder `{name}` here"));
        }
        match self.proofs(&[self.proof_of(name, picture)]).pop() {
            Some(Proof::Yes) => Ok(picture),
            Some(Proof::No(why) | Proof::Unasked(why)) => Err(format!("`{name}`: {why}")),
            None => Err(format!("`{name}` was not proved")),
        }
    }

    pub(crate) fn part(
        &self,
        edge: &str,
        holds: &[Limit],
        asked: &Asked,
        wake: Wake,
    ) -> Result<alloc::boxed::Box<dyn Part>, ProviderError> {
        started().map_err(|why| cibucan::error::not_found(&why))?;
        pipeline::part_of(self, edge, holds, asked, wake)
    }

    /// The edges this build and machine have. Devices and hardware encoders are proved first; FFmpeg's own encoders
    /// are offered as the build lists them, and each is proved by the first run that asks for it: one that fails is
    /// no edge afterwards.
    ///
    /// # Errors
    ///
    /// Never: a build without the libraries answers no edge and says why.
    pub fn edges(&self) -> Result<Edges, ProviderError> {
        let found = match self.listed() {
            Ok(found) => found,
            Err(why) => {
                return Ok(Edges {
                    step: "cibucan_ffmpeg".to_string(),
                    edges: Vec::new(),
                    why: Some(why),
                });
            }
        };
        let broken = |proven: &Proven| {
            let proof = self.proof_of(&proven.name, proven.picture);
            matches!(self.proof_made(&proof), Some(Proof::No(_)))
        };
        Ok(Edges {
            step: "cibucan_ffmpeg".to_string(),
            edges: edges_of(found, broken),
            why: None,
        })
    }

    /// A run of `open`'s edges in this process.
    ///
    /// # Errors
    ///
    /// Unsupported for an edge this build does not have.
    pub fn open(&self, open: &Open, wake: Wake) -> Result<Object<dyn cibucan::Run>, ProviderError> {
        Ok(into_run(Pipeline::open(self, open, wake)?))
    }
}

/// Whether the encoder `name` of the libraries writes `family`.
fn writes(name: &str, family: &str) -> bool {
    encoder::find_by_name(name).is_some_and(|codec| codec.id().name() == family)
}

/// What takes no proof: the decoders the build has and the containers it writes.
fn listing() -> Found {
    let mut found = Found::default();
    for family in PICTURE_CODECS.iter().chain(&SOUND_CODECS) {
        if parts::id_of(family)
            .and_then(ffmpeg::decoder::find)
            .is_some()
        {
            found.decodes.push((*family).to_string());
        }
    }
    for (essence, container) in CONTAINERS {
        if raw::output_to(alloc::boxed::Box::new(std::io::sink()), container).is_ok()
            && !found.writes.iter().any(|have| have == essence)
        {
            found.writes.push(essence.to_string());
        }
    }
    found
}

/// What `library` finds; FFmpeg's own encoders proved when `proved` says so, else as the build lists them. With it,
/// why something could not be asked, when something could not.
fn find(library: &Library, proved: bool) -> (Found, Option<String>) {
    let mut found = listing();
    let mut refused = Refusals::default();
    let mut own = Vec::new();
    let mut apart = Vec::new();
    for (name, picture) in PICTURE_ENCODERS
        .iter()
        .map(|name| (*name, true))
        .chain(SOUND_ENCODERS.iter().map(|name| (*name, false)))
    {
        let Some(codec) = encoder::find_by_name(name) else {
            continue;
        };
        let proven = Proven {
            name: name.to_string(),
            codec: codec.id().name().to_string(),
            picture,
            hardware: hardware_encoder(name),
            surfaces: Vec::new(),
        };
        if proven.hardware {
            apart.push(proven);
        } else {
            own.push(proven);
        }
    }
    if proved {
        let candidates: Vec<Candidate> = own
            .iter()
            .map(|proven| library.proof_of(&proven.name, proven.picture))
            .collect();
        for (proven, proof) in own.into_iter().zip(library.proofs(&candidates)) {
            match proof {
                Proof::Yes => found.encoders.push(proven),
                no => refused.take(&format!("`{}`", proven.name), no),
            }
        }
    } else {
        found.encoders = own;
    }
    #[cfg(test)]
    if let Some(candidates) = &library.apart {
        for (candidate, proof) in candidates.iter().zip(library.proofs(candidates)) {
            refused.take(&candidate.what(), proof);
        }
        found.failed = refused.said;
        return (found, refused.unasked);
    }
    // The rest side by side where they share no device: the system's and vendors' encoders, and each device
    // opening; then each device that opened decoding each codec; then each device's encoder taking its surfaces.
    let mut first: Vec<Candidate> = apart
        .iter()
        .map(|proven| library.proof_of(&proven.name, proven.picture))
        .collect();
    first.extend(DEVICES.iter().map(|kind| Candidate::Opens {
        kind: (*kind).to_string(),
        which: library.which_of_kind(kind),
    }));
    let mut proofs = library.proofs(&first).into_iter();
    for (proven, candidate) in apart.into_iter().zip(&first) {
        match proofs.next() {
            Some(Proof::Yes) => found.encoders.push(proven),
            Some(no) => refused.take(&candidate.what(), no),
            None => {}
        }
    }
    let mut opened = Vec::new();
    for (kind, candidate) in DEVICES.iter().zip(&first[first.len() - DEVICES.len()..]) {
        match proofs.next() {
            Some(Proof::Yes) => opened.push(*kind),
            Some(no) => refused.take(&candidate.what(), no),
            None => {}
        }
    }
    let makers: Vec<(&str, Vec<String>)> = PICTURE_CODECS
        .iter()
        .filter_map(|family| {
            let makers: Vec<String> = found
                .encoders
                .iter()
                .filter(|proven| proven.picture && !proven.hardware && proven.codec == *family)
                .map(|proven| proven.name.clone())
                .collect();
            (!makers.is_empty()).then_some((*family, makers))
        })
        .collect();
    let on: Vec<(&str, Option<String>)> = opened
        .iter()
        .map(|kind| (*kind, library.which_of_kind(kind)))
        .collect();
    let decodes = decoding(library, &mut refused, &makers, &on);
    // Proved apart; opened here only when a step here first uses it.
    let hardware: Vec<String> = found
        .encoders
        .iter()
        .filter(|proven| proven.picture && proven.hardware)
        .map(|proven| proven.name.clone())
        .collect();
    let taking: Vec<Candidate> = opened
        .iter()
        .zip(&decodes)
        .filter_map(|(kind, decodes)| Some((kind, decodes.first()?.1.clone())))
        .flat_map(|(kind, maker)| {
            hardware.iter().map(move |encoder| Candidate::Takes {
                kind: (*kind).to_string(),
                maker: maker.clone(),
                encoder: encoder.clone(),
                which: library.which_of_kind(kind),
            })
        })
        .collect();
    for (candidate, proof) in taking.iter().zip(library.proofs(&taking)) {
        let Candidate::Takes { kind, encoder, .. } = candidate else {
            continue;
        };
        match proof {
            Proof::Yes => {
                if let Some(proven) = found
                    .encoders
                    .iter_mut()
                    .find(|proven| &proven.name == encoder)
                {
                    proven.surfaces.push(surface_of(kind));
                }
            }
            no => refused.take(&candidate.what(), no),
        }
    }
    for (kind, decodes) in opened.into_iter().zip(decodes) {
        if decodes.is_empty() {
            continue;
        }
        found.devices.push(DeviceFound::new(
            kind,
            library.which_of_kind(kind),
            decodes.into_iter().map(|(family, _)| family).collect(),
        ));
    }
    found.failed = refused.said;
    (found, refused.unasked)
}

/// FFmpeg's own encoders of pictures the build has, by the codec each writes: what makes a device a stream to decode.
fn makers() -> Vec<(&'static str, Vec<String>)> {
    PICTURE_CODECS
        .iter()
        .filter_map(|family| {
            let makers: Vec<String> = PICTURE_ENCODERS
                .iter()
                .filter(|name| !hardware_encoder(name) && writes(name, family))
                .map(ToString::to_string)
                .collect();
            (!makers.is_empty()).then_some((*family, makers))
        })
        .collect()
}

/// For each device in `on`, by its kind and which of it, the families of `makers` it decodes, each with the encoder
/// that made its stream. A family the build's decoder has no way onto that kind for takes no proof.
fn decoding(
    library: &Library,
    refused: &mut Refusals,
    makers: &[(&str, Vec<String>)],
    on: &[(&str, Option<String>)],
) -> Vec<Vec<(String, String)>> {
    let mut decodes: Vec<Vec<(String, String)>> = alloc::vec![Vec::new(); on.len()];
    let mut trying: Vec<(usize, &str, &[String])> = Vec::new();
    for (at, (kind, _)) in on.iter().enumerate() {
        for (family, makers) in makers {
            let decoder = parts::id_of(family).and_then(ffmpeg::decoder::find);
            if decoder.is_some_and(|codec| raw::decodes_onto(&codec, kind)) {
                trying.push((at, *family, makers.as_slice()));
            } else {
                refused.said.push(format!(
                    "`{kind}` decoding `{family}`: the libraries have no way to"
                ));
            }
        }
    }
    while !trying.is_empty() {
        let candidates: Vec<Candidate> = trying
            .iter()
            .map(|(at, family, makers)| Candidate::Decodes {
                kind: on[*at].0.to_string(),
                family: (*family).to_string(),
                maker: makers[0].clone(),
                which: on[*at].1.clone(),
            })
            .collect();
        let proofs = library.proofs(&candidates);
        let mut again = Vec::new();
        for ((at, family, makers), (candidate, proof)) in
            trying.into_iter().zip(candidates.iter().zip(proofs))
        {
            match proof {
                Proof::Yes => decodes[at].push((family.to_string(), makers[0].clone())),
                // An encoder only listed may be what failed: the next one makes the stream then.
                Proof::No(_)
                    if makers.len() > 1
                        && library.proofs(&[library.proof_of(&makers[0], true)])
                            != [Proof::Yes] =>
                {
                    again.push((at, family, &makers[1..]));
                }
                no => refused.take(&candidate.what(), no),
            }
        }
        trying = again;
    }
    decodes
}

/// Encodes a second of a tone.
/// The description of [`test_sound`]: two channels at 48 kHz, planar 32-bit floats.
fn test_sound_description() -> Map {
    use cibucan::guatiao::ToValue;
    let sound = cibucan_media::forms::SoundDescription {
        sample_rate: 48_000,
        channels: 2,
        bytes: 4,
        planar: true,
        format: Some("f32".to_string()),
        time_base: Some(TimeBase::of(1, 48_000)),
        ..cibucan_media::forms::SoundDescription::default()
    };
    sound
        .to_value()
        .ok()
        .and_then(|value| Map::try_from(value).ok())
        .unwrap_or_default()
}

/// Block `at` of a tone, 1000 samples long.
fn test_sound(at: i64) -> Option<Unit> {
    let mut sound = frame::Audio::new(
        format::Sample::F32(format::sample::Type::Planar),
        1000,
        ffmpeg::ChannelLayout::default(2),
    );
    sound.set_rate(48_000);
    for channel in 0..2 {
        let samples: &mut [f32] = sound.plane_mut(channel);
        for (n, sample) in samples.iter_mut().enumerate() {
            *sample = ((at as usize * 1000 + n) as f32 * 0.05).sin() * 0.2;
        }
    }
    sound.set_pts(Some(at * 1000));
    raw::sound_unit(&mut sound)
}

fn prove_sound(name: &str) -> Result<(), String> {
    let mut part = Encode::new(name, false, Asked::default());
    let description = test_sound_description();
    let blocks: Vec<Unit> = (0..48).filter_map(test_sound).collect();
    let (packets, _) = run_part(&mut part, &description, blocks)?;
    if packets.is_empty() {
        return Err("it gave nothing".to_string());
    }
    Ok(())
}

/// Encodes a short stream with `maker`, then decodes it on the device: the pictures must come on its surfaces.
/// Answers them, with their description.
fn prove_device(
    kind: &str,
    device: &Arc<raw::Device>,
    maker: &str,
) -> Result<(Vec<Unit>, Map), String> {
    let description = test_description(640, 360);
    let pictures: Vec<Unit> = (0..20)
        .filter_map(|at| test_picture(640, 360, at))
        .collect();
    let mut encode = Encode::new(maker, true, Asked::default());
    let (packets, packets_description) = run_part(&mut encode, &description, pictures)?;
    let packets_description = packets_description.ok_or("the stream was not described")?;
    let mut decode = Decode::new(Some((Arc::clone(device), kind.to_string())));
    let (pictures, described) = run_part(&mut decode, &packets_description, packets)?;
    if let Some(why) = decode.fell_back() {
        return Err(format!("it decoded in memory: {why}"));
    }
    if pictures.is_empty() {
        return Err("it gave no picture".to_string());
    }
    if pictures
        .iter()
        .any(|unit| unit.buffer() != cibucan::unit::buffer::SURFACE)
    {
        return Err("its pictures were not on the device".to_string());
    }
    Ok((
        pictures,
        described.ok_or("the pictures were not described")?,
    ))
}

fn library_need() -> Need {
    Need {
        kind: need::LIBRARY.to_string(),
        name: "FFmpeg's libraries".to_string(),
        amount: None,
        met: true,
    }
}

fn edge(name: &str, takes: Vec<Input>, gives: Vec<Output>, per_unit: f32, lossy: bool) -> Edge {
    Edge {
        name: name.to_string(),
        takes,
        gives,
        needs: alloc::vec![library_need()],
        cost: Cost {
            per_unit,
            ..Cost::default()
        },
        lossy,
        seek: cibucan::model::seek::NONE.to_string(),
        streams: true,
        joins: Some(JOINS.to_string()),
    }
}

fn of_medium(form: &str, what: &str) -> Input {
    Input::of(form).accepting(Limit::exactly("medium", what))
}

/// The edges of what was found, without the encoders `broken` says failed since.
fn edges_of(found: &Found, broken: impl Fn(&Proven) -> bool) -> Vec<Edge> {
    let mut edges = Vec::new();
    let essences = CONTAINERS
        .iter()
        .map(|(essence, _)| *essence)
        .chain(["video/*", "audio/*"]);
    edges.push(edge(
        "split",
        alloc::vec![
            Input::of(BYTES).accepting(Limit::one_of(cibucan::model::bytes::TYPE, essences))
        ],
        alloc::vec![
            Output::of(PACKETS)
                .setting("medium", medium::PICTURE)
                .sharing(),
            Output::of(PACKETS)
                .setting("medium", medium::SOUND)
                .sharing(),
            Output {
                repeats: true,
                ..Output::of(PACKETS).sharing()
            },
        ],
        0.1,
        false,
    ));
    edges.push(edge(
        "decode",
        alloc::vec![of_medium(PACKETS, medium::PICTURE)],
        alloc::vec![Output::of(PICTURE).sharing()],
        2.0,
        false,
    ));
    edges.push(edge(
        "decode.sound",
        alloc::vec![of_medium(PACKETS, medium::SOUND)],
        alloc::vec![Output::of(SAMPLES).sharing()],
        0.2,
        false,
    ));
    for device in &found.devices {
        let mut decode = edge(
            &format!("decode.{}", device.kind),
            alloc::vec![of_medium(PACKETS, medium::PICTURE)],
            alloc::vec![Output {
                on: Some(device.surface.clone()),
                ..Output::of(PICTURE).sharing()
            }],
            1.0,
            false,
        );
        decode.needs.push(Need {
            kind: need::DEVICE.to_string(),
            name: device.kind.clone(),
            amount: None,
            met: true,
        });
        edges.push(decode);
        edges.push(edge(
            &format!("download.{}", device.surface),
            alloc::vec![Input {
                on: alloc::vec![device.surface.clone()],
                ..Input::of(PICTURE)
            }],
            alloc::vec![Output::of(PICTURE).keeping(0).sharing()],
            0.5,
            false,
        ));
    }
    let mut filter = Output::of(PICTURE).keeping(0).sharing();
    for property in [picture_property::WIDTH, picture_property::HEIGHT] {
        filter = filter.obeying(property, &[compare::AT_MOST, compare::EXACTLY]);
    }
    filter = filter
        .obeying(picture_property::LAYOUT, &[compare::EXACTLY])
        .obeying(
            picture_property::FRAME_RATE,
            &[compare::AT_MOST, compare::EXACTLY],
        )
        .obeying(picture_property::INTERLACED, &[compare::EXACTLY])
        .obeying(
            picture_property::ROTATION,
            &[compare::AT_MOST, compare::EXACTLY],
        );
    edges.push(edge(
        "filter.picture",
        alloc::vec![Input::of(PICTURE)],
        alloc::vec![filter],
        0.5,
        true,
    ));
    let sound_filter = Output::of(SAMPLES)
        .keeping(0)
        .sharing()
        .obeying(
            sound_property::SAMPLE_RATE,
            &[compare::AT_MOST, compare::EXACTLY],
        )
        .obeying(
            sound_property::CHANNELS,
            &[compare::AT_MOST, compare::EXACTLY],
        )
        .obeying(sound_property::FORMAT, &[compare::EXACTLY]);
    edges.push(edge(
        "filter.sound",
        alloc::vec![Input::of(SAMPLES)],
        alloc::vec![sound_filter],
        0.1,
        true,
    ));
    for proven in found.encoders.iter().filter(|proven| !broken(proven)) {
        let (takes, cost) = if proven.picture {
            (
                Input {
                    on: proven.surfaces.clone(),
                    ..Input::of(PICTURE)
                },
                if proven.hardware { 1.0 } else { 3.0 },
            )
        } else {
            (Input::of(SAMPLES), 0.3)
        };
        let mut gives = Output::of(PACKETS)
            .setting("codec", proven.codec.as_str())
            .setting(
                "medium",
                if proven.picture {
                    medium::PICTURE
                } else {
                    medium::SOUND
                },
            )
            .sharing();
        // A picture encoder's bit rate may also change while it runs: it is opened anew at the next picture
        // (refused when its setup was said once for a container).
        gives = if proven.picture {
            gives.obeying_changes(BIT_RATE, &[compare::AT_MOST, compare::EXACTLY])
        } else {
            gives.obeying(BIT_RATE, &[compare::AT_MOST, compare::EXACTLY])
        };
        edges.push(edge(
            &format!("encode.{}", proven.name),
            alloc::vec![takes],
            alloc::vec![gives],
            cost,
            true,
        ));
    }
    for essence in &found.writes {
        let bytes = Output::of(BYTES)
            .setting(cibucan::model::bytes::TYPE, essence.as_str())
            .sharing();
        edges.push(edge(
            &format!("join.{essence}"),
            alloc::vec![Input::of(PACKETS)],
            alloc::vec![bytes.clone()],
            0.1,
            false,
        ));
        edges.push(edge(
            &format!("join2.{essence}"),
            alloc::vec![
                of_medium(PACKETS, medium::PICTURE),
                of_medium(PACKETS, medium::SOUND)
            ],
            alloc::vec![bytes],
            0.1,
            false,
        ));
    }
    if has_encoder("mjpeg") {
        edges.push(edge(
            &format!("{}{}", still::EDGE, still::JPEG),
            alloc::vec![
                Input::of(PICTURE)
                    .accepting(Limit::exactly(picture_property::LAYOUT, layout::YUV420P))
            ],
            alloc::vec![
                Output::of(BYTES)
                    .setting(cibucan::model::bytes::TYPE, still::JPEG)
                    .setting(cibucan_media::forms::bytes::TOP, "image")
            ],
            0.5,
            true,
        ));
    }
    edges.extend(subtitles::edge());
    edges
}

/// The forms a run of these edges takes and gives, for a host: the first edge's and the last's.
pub fn forms_of(edges: &[String]) -> (&'static str, &'static str) {
    let first = edges.first().map(String::as_str).unwrap_or_default();
    let last = edges.last().map(String::as_str).unwrap_or_default();
    let takes = if first == "split" {
        BYTES
    } else if first.starts_with("decode") || first.starts_with("join") || first == "cues" {
        PACKETS
    } else if first.contains("sound") {
        SAMPLES
    } else {
        PICTURE
    };
    let gives = if last == "cues" {
        CUES
    } else if last.starts_with("join") || last.starts_with(still::EDGE) {
        BYTES
    } else if last == "split" || last.starts_with("encode") {
        PACKETS
    } else if last.contains("sound") {
        SAMPLES
    } else {
        PICTURE
    };
    (takes, gives)
}
