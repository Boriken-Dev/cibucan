//! FFmpeg as steps on its libraries: split a container into its tracks' packets, decode them (in memory, or on a
//! device that proved it can), filter pictures and sound, encode, and join packets into a container. The libraries'
//! reference-counted packets and frames are the units: a unit holds a reference, a share is another, and nothing is
//! copied on the way except where a picture leaves its device.
//!
//! What is offered is asked of the libraries this process loaded, at run time: an encoder or a device is offered
//! only after it encoded or decoded a few pictures here ([`Library::found`]). Every edge joins with the engine's
//! other edges (`joins = "ffmpeg"`), so neighbours the planner hands over as one stage run as one [`Pipeline`].

mod apart;
mod colour;
pub(crate) mod conversion;
mod parts;
mod pipeline;
mod prove;
pub(crate) mod rules;
pub mod sample;
mod sets;
#[cfg(test)]
mod tests;
mod watch;
mod worker;

use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::time::Duration;
use std::path::PathBuf;
use std::sync::OnceLock;

use cibucan::guatiao::Map;
use cibucan::guatiao::library::{Object, ProviderError};
use cibucan::model::{Cost, Edge, Edges, Input, Limit, Need, Open, Output, compare, need};
use cibucan::unit::Unit;
use cibucan::{BYTES, into_run};
use cibucan_media::formats::medium;
use cibucan_media::forms::{PACKETS, PICTURE, PictureDescription, SAMPLES, TimeBase, layout};
use ffmpeg::{encoder, format, frame};
use ffmpeg_next as ffmpeg;

pub use parts::{
    CONTAINERS, FFMPEG_SURFACE, Timing, Wake, picture_property, sound_property, surface_of,
};
pub use pipeline::Pipeline;
pub use prove::{DEADLINE, PROVE, work_proof};
#[doc(hidden)]
pub use watch::{Doing, doing};
pub use worker::{FINISHED, QUIET, WORDS, WorkerFlow, words_of, work_steps};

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

/// Opens a device of a kind in this process.
type Opener = fn(&str) -> Result<raw::Device, String>;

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
    device: OnceLock<Result<Arc<raw::Device>, String>>,
    open: Opener,
}

impl DeviceFound {
    fn new(kind: &str, decodes: Vec<String>) -> DeviceFound {
        DeviceFound {
            kind: kind.to_string(),
            surface: surface_of(kind),
            decodes,
            device: OnceLock::new(),
            open: |kind| raw::Device::open(kind, None),
        }
    }

    /// Whether it was opened in this process.
    pub fn opened(&self) -> bool {
        self.device.get().is_some_and(Result::is_ok)
    }

    /// The device, opened on first call within `deadline`; why it did not open, kept.
    fn opening(&self, deadline: Duration) -> Result<Arc<raw::Device>, String> {
        self.device
            .get_or_init(|| open_within(self.open, &self.kind, deadline))
            .clone()
    }
}

/// Opens a device of `kind` with `open` on a thread of its own, waiting `deadline` for it: one that does not answer
/// is left behind on its thread, holding what it held.
fn open_within(open: Opener, kind: &str, deadline: Duration) -> Result<Arc<raw::Device>, String> {
    let (said, heard) = std::sync::mpsc::channel();
    let named = kind.to_string();
    std::thread::Builder::new()
        .name("cibucan FFmpeg device".to_string())
        .spawn(move || {
            let _doing = watch::doing(|| format!("opening the device `{named}`"));
            let _ = said.send(open(&named));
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

/// What this build and this machine have, found once for the process.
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

/// What was found, once for the process: made by the first thread that asks, while the others wait for it.
static FOUND: OnceLock<Result<Found, String>> = OnceLock::new();

/// Where the candidates that are not FFmpeg's own code on the processor are proved.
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

/// The engine's steps on its libraries. What they found is the process's, found once, unless the library was made
/// to prove for itself ([`Library::proving`]) or to trust a host's edges ([`Library::for_edges`]).
#[derive(Debug, Default)]
pub struct Library {
    own: Option<OnceLock<Result<Found, String>>>,
    prover: Prover,
    deadline: Option<Duration>,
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

/// Whether `open` is a whole chain, from a container's bytes to a container's: what a worker runs, since only
/// container bytes cross to it.
pub fn whole(open: &Open) -> bool {
    open.edges.first().map(String::as_str) == Some("split")
        && open
            .edges
            .last()
            .is_some_and(|last| last.starts_with("join"))
}
impl Library {
    /// A library that takes `edges` as already proven by whoever chose them, and opens only the devices they name:
    /// what the worker program uses, since proving everything again for each chain costs seconds.
    ///
    /// # Errors
    ///
    /// Why the libraries could not be started, or a device an edge names could not be opened.
    pub fn for_edges(edges: &[String]) -> Result<Self, String> {
        started()?;
        let mut found = Found::default();
        for family in PICTURE_CODECS.iter().chain(&SOUND_CODECS) {
            if parts::id_of(family)
                .and_then(ffmpeg::decoder::find)
                .is_some()
            {
                found.decodes.push((*family).to_string());
            }
        }
        found.writes = CONTAINERS
            .iter()
            .map(|(essence, _)| essence.to_string())
            .collect();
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
                let device = DeviceFound::new(kind, Vec::new());
                let opened = raw::Device::open(kind, None).map(Arc::new);
                opened.clone()?;
                let _ = device.device.set(opened);
                found.devices.push(device);
            }
        }
        let own = OnceLock::new();
        let _ = own.set(Ok(found));
        Ok(Self {
            own: Some(own),
            ..Self::default()
        })
    }

    /// The process's library, whose candidates that are not FFmpeg's own code on the processor are proved in
    /// `worker` when one is given, else as [`Library::default`] does: in the worker beside the running program, or
    /// on threads. What the first library of the process to look found is every library's.
    pub fn with_worker(worker: Option<PathBuf>) -> Self {
        Self {
            prover: worker.map_or(Prover::Beside, Prover::Worker),
            ..Self::default()
        }
    }

    /// A library that finds for itself, not the process's: each candidate that is not FFmpeg's own code on the
    /// processor proved in `worker`, or on a thread of its own when `None`, within `deadline`.
    pub fn proving(worker: Option<PathBuf>, deadline: Duration) -> Self {
        Self {
            own: Some(OnceLock::new()),
            prover: worker.map_or(Prover::Threads, Prover::Worker),
            deadline: Some(deadline),
            #[cfg(test)]
            apart: None,
        }
    }

    /// What this build and machine have: found on first call, by running each candidate, and kept. Each candidate
    /// that is not FFmpeg's own code on the processor is proved apart under a deadline ([`DEADLINE`]).
    ///
    /// # Errors
    ///
    /// Why the libraries could not be started.
    pub fn found(&self) -> Result<&Found, String> {
        let finding = || {
            started()?;
            Ok(find(self))
        };
        match &self.own {
            Some(own) => own.get_or_init(finding),
            None => FOUND.get_or_init(finding),
        }
        .as_ref()
        .map_err(Clone::clone)
    }

    /// The worker candidates are proved in, if any.
    fn prover(&self) -> Option<PathBuf> {
        match &self.prover {
            Prover::Beside => cibucan_kit::beside(crate::library::WORKER)
                .or_else(|| cibucan_kit::beside(crate::library::PACKED_WORKER)),
            Prover::Worker(worker) => Some(worker.clone()),
            Prover::Threads => None,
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
        let found = self.found()?;
        found
            .devices
            .iter()
            .find(|found| found.kind == kind)
            .map(|found| found.opening(deadline))
            .transpose()
    }

    pub(crate) fn encodes_pictures(&self, name: &str) -> Option<bool> {
        let found = self.found().ok()?;
        found
            .encoders
            .iter()
            .find(|proven| proven.name == name)
            .map(|proven| proven.picture)
    }

    pub(crate) fn part(
        &self,
        edge: &str,
        holds: &[Limit],
        asked: &Asked,
        wake: Wake,
    ) -> Result<alloc::boxed::Box<dyn Part>, ProviderError> {
        self.found()
            .map_err(|why| cibucan::error::not_found(&why))?;
        pipeline::part_of(self, edge, holds, asked, wake)
    }

    /// The edges this build and machine have.
    ///
    /// # Errors
    ///
    /// Never: a build without the libraries answers no edge and says why.
    pub fn edges(&self) -> Result<Edges, ProviderError> {
        let found = match self.found() {
            Ok(found) => found,
            Err(why) => {
                return Ok(Edges {
                    step: "cibucan_ffmpeg".to_string(),
                    edges: Vec::new(),
                    why: Some(why),
                });
            }
        };
        Ok(Edges {
            step: "cibucan_ffmpeg".to_string(),
            edges: edges_of(found),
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

fn find(library: &Library) -> Found {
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
    let worker = library.prover();
    let worker = worker.as_deref();
    // FFmpeg's own encoders on the processor are proved here; the others apart, under a deadline.
    let mut pictures: Vec<Unit> = (0..12)
        .filter_map(|at| test_picture(320, 240, at))
        .collect();
    let picture_description = test_description(320, 240);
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
            continue;
        }
        let _doing = watch::doing(|| format!("proving `{name}`"));
        let proved = if picture {
            let mut part = Encode::new(name, true, Asked::default());
            let shares: Vec<Unit> = pictures.iter_mut().filter_map(Unit::share).collect();
            match run_part(&mut part, &picture_description, shares) {
                Ok((packets, _)) if !packets.is_empty() => Ok(()),
                Ok(_) => Err("it gave nothing".to_string()),
                Err(why) => Err(why),
            }
        } else {
            prove_sound(name)
        };
        match proved {
            Ok(()) => found.encoders.push(proven),
            Err(why) => found.failed.push(format!("`{name}`: {why}")),
        }
    }
    let deadline = library.deadline.unwrap_or(DEADLINE);
    #[cfg(test)]
    if let Some(candidates) = &library.apart {
        for (candidate, proof) in candidates
            .iter()
            .zip(prove::prove_beside(candidates, worker, deadline))
        {
            if let Proof::No(why) = proof {
                found.failed.push(format!("{}: {why}", candidate.what()));
            }
        }
        return found;
    }
    // The rest apart, side by side where they share no device: the system's and vendors' encoders, and each device
    // opening; then each device that opened decoding each codec; then each device's encoder taking its surfaces.
    let mut first: Vec<Candidate> = apart
        .iter()
        .map(|proven| Candidate::Encodes {
            name: proven.name.clone(),
            picture: proven.picture,
        })
        .collect();
    first.extend(DEVICES.iter().map(|kind| Candidate::Opens {
        kind: (*kind).to_string(),
    }));
    let mut proofs = prove::prove_beside(&first, worker, deadline).into_iter();
    for (proven, candidate) in apart.into_iter().zip(&first) {
        match proofs.next() {
            Some(Proof::Yes) => found.encoders.push(proven),
            Some(Proof::No(why)) => found.failed.push(format!("{}: {why}", candidate.what())),
            None => {}
        }
    }
    let mut opened = Vec::new();
    for (kind, candidate) in DEVICES.iter().zip(&first[first.len() - DEVICES.len()..]) {
        match proofs.next() {
            Some(Proof::Yes) => opened.push(*kind),
            Some(Proof::No(why)) => found.failed.push(format!("{}: {why}", candidate.what())),
            None => {}
        }
    }
    // A stream for a device to decode is made by FFmpeg's own encoder of its codec.
    let makers: Vec<(&str, String)> = PICTURE_CODECS
        .iter()
        .filter_map(|family| {
            let maker = found
                .encoders
                .iter()
                .find(|proven| proven.picture && !proven.hardware && proven.codec == *family)?;
            Some((*family, maker.name.clone()))
        })
        .collect();
    let decoding: Vec<Candidate> = opened
        .iter()
        .flat_map(|kind| {
            makers.iter().map(|(family, maker)| Candidate::Decodes {
                kind: (*kind).to_string(),
                family: (*family).to_string(),
                maker: maker.clone(),
            })
        })
        .collect();
    let mut decodes: Vec<Vec<(String, String)>> = alloc::vec![Vec::new(); opened.len()];
    for (candidate, proof) in decoding
        .iter()
        .zip(prove::prove_beside(&decoding, worker, deadline))
    {
        let Candidate::Decodes {
            kind,
            family,
            maker,
        } = candidate
        else {
            continue;
        };
        match proof {
            Proof::Yes => {
                if let Some(at) = opened.iter().position(|opened| opened == kind) {
                    decodes[at].push((family.clone(), maker.clone()));
                }
            }
            Proof::No(why) => found.failed.push(format!("{}: {why}", candidate.what())),
        }
    }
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
            })
        })
        .collect();
    for (candidate, proof) in taking
        .iter()
        .zip(prove::prove_beside(&taking, worker, deadline))
    {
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
            Proof::No(why) => found.failed.push(format!("{}: {why}", candidate.what())),
        }
    }
    for (kind, decodes) in opened.into_iter().zip(decodes) {
        if decodes.is_empty() {
            continue;
        }
        found.devices.push(DeviceFound::new(
            kind,
            decodes.into_iter().map(|(family, _)| family).collect(),
        ));
    }
    found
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

/// The edges of what was found.
fn edges_of(found: &Found) -> Vec<Edge> {
    let mut edges = Vec::new();
    let essences: Vec<&str> = CONTAINERS.iter().map(|(essence, _)| *essence).collect();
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
    for proven in &found.encoders {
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
    edges
}

/// The forms a run of these edges takes and gives, for a host: the first edge's and the last's.
pub fn forms_of(edges: &[String]) -> (&'static str, &'static str) {
    let first = edges.first().map(String::as_str).unwrap_or_default();
    let last = edges.last().map(String::as_str).unwrap_or_default();
    let takes = if first == "split" {
        BYTES
    } else if first.starts_with("decode") || first.starts_with("join") {
        PACKETS
    } else if first.contains("sound") {
        SAMPLES
    } else {
        PICTURE
    };
    let gives = if last.starts_with("join") {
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
