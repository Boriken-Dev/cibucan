//! The parts a run of FFmpeg's steps is made of: split, decode, download, filter, encode and join. Each takes units
//! and gives units, synchronously, without waiting: what the libraries made is handed on by reference, and a part
//! that cannot take more now hands the unit back. Split reads on a thread of its own, since the libraries' input
//! waits for bytes; it wakes the run when it has packets or room.

use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt::Display;
use core::time::Duration;
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Instant;

use cibucan::guatiao::library::ProviderError;
use cibucan::guatiao::{Bytes, FromValue, Map, Value};
use cibucan::model::{Ask, Limit};
use cibucan::unit::{Pool, Unit, unit_of_vec};
use cibucan_media::formats::medium;
use cibucan_media::forms::{
    PacketDescription, PictureDescription, PixelAspect, SoundDescription, TimeBase, Visible,
    detail, framing, layout, property, request,
};
use ffmpeg::color::Range;
use ffmpeg::util::error::EAGAIN;
use ffmpeg::{
    Dictionary, Packet, Rational, Rescale, codec, decoder, encoder, filter, format, frame, media,
};
use ffmpeg_next as ffmpeg;

use super::colour::Colour;
use super::rules::{
    APART_SECONDS, Clock, JUMP_AHEAD_SECONDS, Jump, Marks, NANOSECONDS, Side, TOLD_BY, Timeline,
    WentBack, bitrate_for, mpeg_rate, rate_of,
};
use super::sets::with_sets;
use crate::arguments::{BLANK, Keyframes, SHAPE_SAID, Sides, fitted_to_multiples, multiple, sides};
use crate::library::told;
use crate::raw;

/// Surfaces a decoder on a device keeps beyond what it needs itself: what may be held downstream at once.
pub(crate) const SPARE: u32 = 16;

/// What a part calls when it has something or room: the run's signal.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// Units a part holds ready to give before it stops taking more.
const ROOM: usize = 8;

/// A failure of the libraries, said for a person.
pub(crate) fn failed(what: &str, why: impl Display) -> ProviderError {
    cibucan::error::internal(&format!("{what}: {why}"))
}

fn again(error: &ffmpeg::Error) -> bool {
    matches!(error, ffmpeg::Error::Other { errno } if *errno == EAGAIN)
}

/// Whether an encoder's packet holds nothing: Media Foundation's encoders give one now and then. There is nothing
/// to write, and a container refuses it.
fn nothing_in(packet: &ffmpeg::Packet) -> bool {
    packet.size() == 0
}

/// How long each call of one part's work took, in nanoseconds, kept in memory made once.
#[derive(Debug, Clone)]
pub struct Timing {
    /// What was timed: `decode`, `filter`, `encode`, `copy`, `split`, `join`.
    pub name: &'static str,
    /// Each call's nanoseconds, up to the room made at the start.
    pub calls: Vec<u32>,
}

impl Timing {
    fn new(name: &'static str) -> Timing {
        Timing {
            name,
            calls: Vec::with_capacity(1 << 15),
        }
    }

    fn time<T>(&mut self, work: impl FnOnce() -> T) -> T {
        let began = Instant::now();
        let done = work();
        if self.calls.len() < self.calls.capacity() {
            self.calls
                .push(u32::try_from(began.elapsed().as_nanos()).unwrap_or(u32::MAX));
        }
        done
    }
}

/// One part of a run.
pub(crate) trait Part: Send {
    /// How many inputs it takes.
    fn inputs(&self) -> u32 {
        1
    }

    /// Input `input`'s description, once known.
    fn described(&mut self, input: u32, description: &Map) -> Result<(), ProviderError>;

    /// Takes `unit`; hands it back when it has no room now.
    fn put(&mut self, input: u32, unit: Unit) -> Result<Option<Unit>, ProviderError>;

    /// No more on `input`.
    fn end(&mut self, input: u32) -> Result<(), ProviderError>;

    /// How many outputs it has now.
    fn outputs(&self) -> u32 {
        1
    }

    /// The next unit of `output`, if there is one now.
    fn take(&mut self, output: u32) -> Result<Option<Unit>, ProviderError>;

    /// Whether `output` has given everything.
    fn ended(&self, output: u32) -> bool;

    /// Output `output`'s description, once known.
    fn describe(&self, output: u32) -> Option<Map>;

    /// Its timings.
    fn timings(&self) -> Vec<Timing> {
        Vec::new()
    }

    /// Why it failed on a thread of its own, if it did: what no output may yet say.
    fn check(&self) -> Result<(), ProviderError> {
        Ok(())
    }

    /// Holds output `output` to `limit` from now on; unsupported by default.
    fn hold(&mut self, output: u32, limit: &Limit) -> Result<(), ProviderError> {
        let _ = (output, limit);
        Err(cibucan::error::unsupported(
            "this part takes no limit while it runs",
        ))
    }

    /// A request about output `output`; unsupported by default.
    fn ask(&mut self, output: u32, name: &str, value: &Value) -> Result<(), ProviderError> {
        let _ = (output, name, value);
        Err(cibucan::error::unsupported("this part knows no request"))
    }

    /// What it asks of what feeds it, each once.
    fn asking(&mut self) -> Vec<Ask> {
        Vec::new()
    }

    /// How many times output `output`'s description changed after its first: counted when the first unit read by
    /// the new one is next to be taken, so a run tells the change in its place.
    fn changes(&self, output: u32) -> u64 {
        let _ = output;
        0
    }

    /// Whether it knows [`GIVE_HELD`](cibucan::model::request::GIVE_HELD).
    fn gives_held(&self) -> bool {
        false
    }

    /// Whether it is still giving what it was asked to give: the part after it is asked only once it is not.
    fn giving(&self) -> bool {
        false
    }
    /// What it holds and how far it is, for a person watching a run that stopped.
    fn state(&self) -> String {
        String::new()
    }

    /// An encoder stands in for one that gives only the packets `gives` answers true for, by number; other
    /// parts ignore it.
    #[cfg(test)]
    fn stand_in(&mut self, gives: fn(u64) -> bool) {
        let _ = gives;
    }

    /// An encoder does `first` when its input ends, and fails as that does; other parts ignore it.
    #[cfg(test)]
    fn stand_in_at_end(&mut self, first: fn() -> Result<(), ProviderError>) {
        let _ = first;
    }
}

/// The size a picture of `picture` is made at: what is shown, when its surfaces are larger.
pub(crate) fn shown(picture: &PictureDescription) -> (u32, u32) {
    picture
        .visible
        .map_or((picture.width, picture.height), |visible| {
            (visible.width, visible.height)
        })
}

/// Whether `new` is the same flow of pictures as `old` as far as a frame made from its units goes: size, layout,
/// surface and time base. What changes nothing of that (colour, rate) may change while a part runs.
pub(crate) fn same_pictures(old: &Map, new: &Map) -> bool {
    match (PictureDescription::of(old), PictureDescription::of(new)) {
        (Some(old), Some(new)) => {
            shown(&old) == shown(&new)
                && old.layout == new.layout
                && old.surface == new.surface
                && old.time_base == new.time_base
                && old.pixel_aspect == new.pixel_aspect
                && old.rotation == new.rotation
        }
        _ => false,
    }
}

/// As [`same_pictures`], for sound: rate, channels and samples.
pub(crate) fn same_sound(old: &Map, new: &Map) -> bool {
    match (read_sound(old), read_sound(new)) {
        (Some(old), Some(new)) => {
            old.sample_rate == new.sample_rate
                && old.channels == new.channels
                && old.bytes == new.bytes
                && old.planar == new.planar
                && old.format == new.format
                && old.time_base == new.time_base
                && old.speakers == new.speakers
        }
        _ => false,
    }
}

/// Whether a track written as `old` may go on as `new`: the same codec, setup, size, rate and channels and clock.
/// Pictures in a transport stream carry their setup and size in the stream itself (`in_band`), so there the codec
/// and clock alone must hold; its sound is written with a header made from the first setup, so not sound.
pub(crate) fn same_track(old: &PacketDescription, new: &PacketDescription, in_band: bool) -> bool {
    if old.codec != new.codec || old.medium != new.medium || old.time_base != new.time_base {
        return false;
    }
    if in_band && old.medium == medium::PICTURE {
        return true;
    }
    old.setup == new.setup
        && old.width == new.width
        && old.height == new.height
        && old.sample_rate == new.sample_rate
        && old.channels == new.channels
        && old.pixel_aspect == new.pixel_aspect
        && old.rotation == new.rotation
}

/// The descriptions a part's output said, each from the unit it begins at, so a run tells a change in its place:
/// [`Part::changes`] counts one when the next unit to be taken is the first of a new one, and [`Part::describe`]
/// says the description of the last unit taken (the first, before any).
#[derive(Debug, Default)]
pub(crate) struct Telling {
    /// Descriptions not yet passed, each with the number of the first unit made under it.
    said: VecDeque<(u64, Map)>,
    made: u64,
    taken: u64,
    /// Changes already passed.
    reached: u64,
}

impl Telling {
    /// The units made from now on are of `description`. Unless `again`, a description equal to the one in force is
    /// no change; `again` tells it anew (an encoder opened anew).
    pub(crate) fn say(&mut self, description: Map, again: bool) {
        if let Some((at, last)) = self.said.back_mut() {
            if *last == description && !again {
                return;
            }
            if *at == self.made {
                // Nothing was made under the last one: it never held.
                *last = description;
                let len = self.said.len();
                if len >= 2 && self.said[len - 2].1 == self.said[len - 1].1 && !again {
                    self.said.pop_back();
                }
                return;
            }
        }
        self.said.push_back((self.made, description));
    }

    /// A unit was made under the description in force.
    pub(crate) fn made(&mut self) {
        self.made += 1;
    }

    /// A unit was taken.
    pub(crate) fn taken(&mut self) {
        self.taken += 1;
        while self.said.len() > 1 && self.said[1].0 < self.taken {
            self.said.pop_front();
            self.reached += 1;
        }
    }

    /// The description of the last unit taken; the first before any.
    pub(crate) fn describe(&self) -> Option<Map> {
        self.said
            .front()
            .map(|(_, description)| description.clone())
    }

    /// Changes reached by the next unit to be taken.
    pub(crate) fn changes(&self) -> u64 {
        let next = self
            .said
            .iter()
            .skip(1)
            .filter(|(at, _)| *at <= self.taken && *at < self.made)
            .count();
        self.reached + next as u64
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Names.

/// The time base of the libraries as a flow says it.
pub(crate) fn time_base_of(rational: Rational) -> TimeBase {
    TimeBase::of(
        u32::try_from(rational.numerator()).unwrap_or(1),
        u32::try_from(rational.denominator()).unwrap_or(1).max(1),
    )
}

/// A flow's time base as the libraries say it.
pub(crate) fn rational_of(time_base: TimeBase) -> Rational {
    Rational(
        i32::try_from(time_base.num).unwrap_or(1),
        i32::try_from(time_base.den).unwrap_or(1).max(1),
    )
}

/// The codec the libraries know by `family`: their name for the codec (`h264`, `dts`), else for a decoder or an encoder.
pub(crate) fn id_of(family: &str) -> Option<codec::Id> {
    raw::codec_named(family)
        .or_else(|| decoder::find_by_name(family).map(|found| found.id()))
        .or_else(|| encoder::find_by_name(family).map(|found| found.id()))
}

/// A picture layout's name for a pixel format of the libraries: the well-known ones by this crate's names, any
/// other by the libraries' own. One that only says full range is the layout it has: the range is said beside it.
pub(crate) fn layout_of(pixel: format::Pixel) -> String {
    match raw::plain_of(pixel).unwrap_or(pixel) {
        format::Pixel::YUV420P => layout::YUV420P.to_string(),
        format::Pixel::NV12 => layout::NV12.to_string(),
        format::Pixel::RGBA => layout::RGBA8.to_string(),
        format::Pixel::BGRA => layout::BGRA8.to_string(),
        format::Pixel::YUV422P => layout::YUV422P.to_string(),
        format::Pixel::YUV444P => layout::YUV444P.to_string(),
        format::Pixel::P010LE => layout::P010.to_string(),
        format::Pixel::YUV420P10LE => layout::YUV420P10.to_string(),
        format::Pixel::YUV422P10LE => layout::YUV422P10.to_string(),
        format::Pixel::YUV444P10LE => layout::YUV444P10.to_string(),
        format::Pixel::RGB24 => layout::RGB8.to_string(),
        format::Pixel::GRAY8 => layout::LUMA8.to_string(),
        other => other.descriptor().map_or_else(
            || "unknown".to_string(),
            |described| described.name().to_string(),
        ),
    }
}

/// The pixel format a layout names.
pub(crate) fn pixel_of(name: &str) -> Option<format::Pixel> {
    Some(match name {
        layout::YUV420P => format::Pixel::YUV420P,
        layout::NV12 => format::Pixel::NV12,
        layout::RGBA8 => format::Pixel::RGBA,
        layout::BGRA8 => format::Pixel::BGRA,
        layout::YUV422P => format::Pixel::YUV422P,
        layout::YUV444P => format::Pixel::YUV444P,
        layout::P010 => format::Pixel::P010LE,
        layout::YUV420P10 => format::Pixel::YUV420P10LE,
        layout::YUV422P10 => format::Pixel::YUV422P10LE,
        layout::YUV444P10 => format::Pixel::YUV444P10LE,
        layout::RGB8 => format::Pixel::RGB24,
        layout::LUMA8 => format::Pixel::GRAY8,
        other => other.parse::<format::Pixel>().ok()?,
    })
}

/// A sample format's name as a sound flow says it.
fn sample_name(sample: format::Sample) -> &'static str {
    match sample {
        format::Sample::U8(_) => "u8",
        format::Sample::I16(_) => "s16",
        format::Sample::I32(_) => "s32",
        format::Sample::I64(_) => "s64",
        format::Sample::F32(_) => "f32",
        format::Sample::F64(_) => "f64",
        format::Sample::None => "none",
    }
}

/// The sample format a sound flow names, planar or not.
fn sample_of(name: Option<&str>, bytes: u32, planar: bool) -> format::Sample {
    use format::sample::Type;
    let kind = if planar { Type::Planar } else { Type::Packed };
    match (name, bytes) {
        (Some("u8"), _) | (None, 1) => format::Sample::U8(kind),
        (Some("s32"), _) | (None, 4) => format::Sample::I32(kind),
        (Some("f32"), _) => format::Sample::F32(kind),
        (Some("f64"), _) => format::Sample::F64(kind),
        (Some("s64"), _) | (None, 8) => format::Sample::I64(kind),
        _ => format::Sample::I16(kind),
    }
}

/// The surface kind a device of the libraries makes: `d3d11va` makes `d3d11` and `videotoolbox` makes
/// `cvpixelbuffer`, as [`cibucan_media::surface`] defines them. Every other device's pictures are FFmpeg's own frames,
/// named `ffmpeg.<device>` (`ffmpeg.cuda`, `ffmpeg.mediacodec`) and read by these steps alone: nothing else may
/// read them as a kind `surface` defines.
pub fn surface_of(device: &str) -> String {
    match device {
        "d3d11va" => cibucan_media::surface::D3D11.name.to_string(),
        "videotoolbox" => cibucan_media::surface::CVPIXELBUFFER.name.to_string(),
        other => format!("{FFMPEG_SURFACE}{other}"),
    }
}

/// What the name of a surface kind that only FFmpeg's steps read begins with.
pub const FFMPEG_SURFACE: &str = "ffmpeg.";

fn picture_description(
    frame: &frame::Video,
    time_base: Rational,
    frame_rate: Option<u32>,
    surface: Option<&str>,
) -> Map {
    let layout = raw::surface_layout(frame).unwrap_or(frame.format());
    let interlaced = raw::is_interlaced(frame);
    let surface = surface.filter(|_| raw::on_device(frame));
    let facts = surface.and_then(|_| raw::surface_facts(frame, SPARE));
    let (width, height) = (frame.width(), frame.height());
    let mut picture = PictureDescription {
        width,
        height,
        layout: layout_of(layout),
        frame_rate,
        interlaced: Some(interlaced),
        surface: surface.map(str::to_string),
        time_base: Some(time_base_of(time_base)),
        detail: Some(detail::PICTURE.to_string()),
        pixel_aspect: raw::frame_pixel_aspect(frame)
            .map(|(width, height)| PixelAspect { width, height }),
        ..PictureDescription::default()
    };
    if let Some(facts) = facts {
        // A surface is padded to whole blocks: the picture is the surface, the part shown is the frame.
        if facts.width > width || facts.height > height {
            picture.width = facts.width.max(width);
            picture.height = facts.height.max(height);
            picture.visible = Some(Visible {
                left: 0,
                top: 0,
                width,
                height,
            });
        }
        picture.device = facts.device;
        picture.readers = (!facts.readers.is_empty())
            .then(|| facts.readers.iter().map(ToString::to_string).collect());
        picture.held = Some(facts.spare);
    }
    Colour::of_frame(frame).into_description(&mut picture);
    picture.to_map()
}

/// `description` of pictures, said to be turned `rotation` degrees clockwise when shown.
fn turned(description: Map, rotation: Option<u32>) -> Map {
    match PictureDescription::of(&description) {
        Some(mut picture) if picture.rotation != rotation => {
            picture.rotation = rotation;
            picture.to_map()
        }
        _ => description,
    }
}

fn sound_description(frame: &frame::Audio, time_base: Rational) -> Map {
    let sample = frame.format();
    SoundDescription {
        sample_rate: frame.rate(),
        channels: u32::from(frame.channels()),
        bytes: u32::try_from(sample.bytes()).unwrap_or(2),
        planar: sample.is_planar(),
        format: Some(sample_name(sample).to_string()),
        time_base: Some(time_base_of(time_base)),
        speakers: raw::speakers_of(frame),
    }
    .to_map()
}

/// The libraries' text for the layout of `frame`'s channels.
fn frame_layout(frame: &frame::Audio) -> String {
    raw::layout_text(
        raw::speakers_of(frame).as_deref(),
        u32::from(frame.channels()),
    )
}

/// The samples' format of the same kind, interleaved.
fn packed(sample: format::Sample) -> format::Sample {
    use format::sample::Type::Packed;
    match sample {
        format::Sample::U8(_) => format::Sample::U8(Packed),
        format::Sample::I16(_) => format::Sample::I16(Packed),
        format::Sample::I32(_) => format::Sample::I32(Packed),
        format::Sample::I64(_) => format::Sample::I64(Packed),
        format::Sample::F32(_) => format::Sample::F32(Packed),
        format::Sample::F64(_) => format::Sample::F64(Packed),
        format::Sample::None => format::Sample::None,
    }
}

/// Planar sound of more channels than a unit has parts, interleaved into one part: the one copy it costs, made by
/// the libraries' own conversion.
struct Packer {
    graph: Option<(String, filter::Graph)>,
    frame: frame::Audio,
}

impl Packer {
    fn new() -> Packer {
        Packer {
            graph: None,
            frame: frame::Audio::empty(),
        }
    }

    /// Whether `frame` must be interleaved to fit a unit.
    fn needed(frame: &frame::Audio) -> bool {
        frame.format().is_planar() && usize::from(frame.channels()) > cibucan::unit::MAX_PARTS
    }

    /// `frame` interleaved, in a frame of its own.
    fn pack(
        &mut self,
        frame: &frame::Audio,
        time_base: Rational,
    ) -> Result<&mut frame::Audio, ProviderError> {
        let args = format!(
            "time_base={}/{}:sample_rate={}:sample_fmt={}:channel_layout={}",
            time_base.numerator(),
            time_base.denominator().max(1),
            frame.rate(),
            frame.format().name(),
            frame_layout(frame)
        );
        if self.graph.as_ref().is_none_or(|(made, _)| *made != args) {
            let spec = format!("aformat=sample_fmts={}", packed(frame.format()).name());
            let graph = graph_of("abuffer", &args, "abuffersink", &spec)
                .map_err(|why| failed("sound could not be interleaved", why))?;
            self.graph = Some((args, graph));
        }
        let Some((_, graph)) = self.graph.as_mut() else {
            return Err(cibucan::error::internal("no conversion"));
        };
        graph
            .get("in")
            .ok_or_else(|| cibucan::error::internal("no way in"))?
            .source()
            .add(frame)
            .map_err(|why| failed("sound could not be interleaved", why))?;
        let mut sink = graph
            .get("out")
            .ok_or_else(|| cibucan::error::internal("no way out"))?;
        raw::next_frame(&mut sink.sink(), &mut self.frame)
            .map_err(|why| failed("sound could not be interleaved", why))?;
        // The filters count in samples; the sound stays on the clock it came with.
        let counted = sink.sink().time_base();
        let at = self.frame.pts();
        self.frame
            .set_pts(at.map(|at| at.rescale(counted, time_base)));
        Ok(&mut self.frame)
    }
}

fn read_sound(description: &Map) -> Option<SoundDescription> {
    use cibucan::guatiao::{FromValue, Value};
    SoundDescription::from_value(&Value::from(description.clone())).ok()
}

// ---------------------------------------------------------------------------------------------------------------
// Split: a container's bytes to its tracks' packets.

/// Containers the libraries read, by the essence of their type, and the libraries' name for each to write.
pub const CONTAINERS: [(&str, &str); 8] = [
    ("video/mp2t", "mpegts"),
    ("video/mp4", "mp4"),
    ("audio/mp4", "mp4"),
    ("video/x-matroska", "matroska"),
    ("audio/x-matroska", "matroska"),
    ("video/webm", "webm"),
    ("audio/aac", "adts"),
    ("audio/mpeg", "mp3"),
];

/// Bytes a split holds before it stops taking more.
const SPLIT_IN: usize = 16;
/// Packets a split holds before its reader waits.
const SPLIT_OUT: usize = 256;

struct SplitState {
    input: VecDeque<Unit>,
    at: usize,
    input_ended: bool,
    cancelled: bool,
    outputs: Vec<(VecDeque<Unit>, Map)>,
    /// The container's head was read, and its tracks are the outputs there are: there may be none.
    headed: bool,
    queued: usize,
    done: bool,
    failed: Option<String>,
    /// A kept clock went back: what is given is what came before it, and the outputs then end as at the input's end.
    went_back: bool,
    /// Since when the input is waited for, once it went back.
    waiting: Option<Instant>,
}

struct SplitShared {
    state: Mutex<SplitState>,
    changed: Condvar,
    wake: Wake,
}

impl SplitShared {
    fn state(&self) -> std::sync::MutexGuard<'_, SplitState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What the libraries read: the units offered, in order, waiting for more.
struct UnitReader(Arc<SplitShared>);

/// A reader of the split's own, read no more once the split was dropped.
struct OwnReader(Box<dyn std::io::Read + Send>, Arc<SplitShared>);

impl std::io::Read for OwnReader {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        if self.1.state().cancelled {
            return Err(std::io::Error::other("cancelled"));
        }
        self.0.read(into)
    }
}

impl std::io::Read for UnitReader {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        let mut state = self.0.state();
        loop {
            if state.cancelled {
                return Err(std::io::Error::other("cancelled"));
            }
            let at = state.at;
            if let Some(front) = state.input.front() {
                let bytes = front.bytes(0).unwrap_or(&[]);
                let len = bytes.len();
                let from = at.min(len);
                let count = (len - from).min(into.len());
                into[..count].copy_from_slice(&bytes[from..from + count]);
                state.at = from + count;
                if state.at >= len {
                    state.input.pop_front();
                    state.at = 0;
                    drop(state);
                    (self.0.wake)();
                    if count == 0 {
                        state = self.0.state();
                        continue;
                    }
                }
                return Ok(count);
            }
            if state.input_ended {
                return Ok(0);
            }
            state = self
                .0
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// How a split reads its container.
#[derive(Debug, Clone, Default)]
pub(crate) struct Reading {
    /// Whose clock its packets are on: one clock for every track.
    pub clock: Clock,
    /// Which tracks are its outputs.
    pub tracks: Tracks,
    /// How long the container is looked at to know its tracks, in microseconds, and in bytes; the libraries' own
    /// when `None`.
    pub look: Option<u32>,
    /// A broadcast's damage is passed over: packets marked corrupt are dropped, and a read that fails is tried
    /// again, [`FAILED_READS`] times in a row.
    pub damaged: bool,
    /// The picture is placed by when it is shown, as what decodes it needs, and one that comes before any a decoder
    /// can begin at, or needs one that did, is not given; else by when it is decoded.
    pub shown: bool,
    /// The input comes as it is made: fewer pictures are waited for to know their rate.
    pub live: bool,
}

/// Which of a container's tracks a split gives. A still picture attached to a file is never one of its pictures.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum Tracks {
    /// Every one: the main picture, the main sound, then the others.
    #[default]
    All,
    /// The picture of this number, counted from 0 among the pictures, then the sounds.
    Of {
        picture: Option<u32>,
        sounds: Sounds,
    },
    /// The subtitle track of this number alone, counted from 0 among them.
    Text(u32),
}

/// Which of a container's sounds a split gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sounds {
    /// The one of this number, counted from 0 among the sounds.
    Number(u32),
    /// Every one, in the container's order.
    Every,
}

/// How many times in a row a damaged container may fail to give a packet before it is given up on.
const FAILED_READS: u32 = 64;
/// Packets read before a track of framed AAC is described by its first frame.
const EARLY: usize = 512;
/// Pictures passed over before one a decoder can begin at, before they are given as they are: a stream may mark
/// none.
const LEADING: u32 = 600;
/// The most packets of sound held while the picture that says where the output begins is waited for.
const HELD_FOR_A_PICTURE: usize = 4096;
/// How much sound, by its own times, is held for a picture of which nothing has come, in seconds.
const PICTURE_WAIT_SECONDS: i64 = 5;

/// How far a transport stream's clock goes before it is at zero again: the 33 bits of a stamp.
const TURN: i64 = 1 << 33;

/// How long the input is waited for, in all, once a kept clock went back, for what tracks still have of before it.
const APART: Duration = Duration::from_secs(APART_SECONDS as u64);

/// Split: one input of a container's bytes; outputs, once it has read the container's head: its main picture track
/// first, its main sound track second, then the others in the container's order. Its packets are placed on the
/// clock `Reading::clock` says, one for all its tracks.
pub(crate) struct Split {
    shared: Arc<SplitShared>,
    thread: Option<JoinHandle<()>>,
    timing: Arc<Mutex<Timing>>,
}

impl Split {
    pub(crate) fn start(wake: Wake) -> Result<Split, ProviderError> {
        Split::with(wake, Reading::default())
    }

    /// A split that reads as `reading` says.
    pub(crate) fn with(wake: Wake, reading: Reading) -> Result<Split, ProviderError> {
        Split::reads(None, wake, reading)
    }

    /// A split that reads its container from `reader`, on its own thread, and takes no units. A reader that waits
    /// for good holds that thread, not whoever drops the split.
    pub(crate) fn over(
        reader: Box<dyn std::io::Read + Send>,
        wake: Wake,
        reading: Reading,
    ) -> Result<Split, ProviderError> {
        Split::reads(Some(reader), wake, reading)
    }

    fn reads(
        reader: Option<Box<dyn std::io::Read + Send>>,
        wake: Wake,
        reading: Reading,
    ) -> Result<Split, ProviderError> {
        let own_reader = reader.is_some();
        let shared = Arc::new(SplitShared {
            state: Mutex::new(SplitState {
                input: VecDeque::with_capacity(SPLIT_IN),
                at: 0,
                input_ended: false,
                cancelled: false,
                outputs: Vec::new(),
                headed: false,
                queued: 0,
                done: false,
                failed: None,
                went_back: false,
                waiting: None,
            }),
            changed: Condvar::new(),
            wake,
        });
        let timing = Arc::new(Mutex::new(Timing::new("split")));
        let read = Arc::clone(&shared);
        let timed = Arc::clone(&timing);
        let thread = std::thread::Builder::new()
            .name("cibucan FFmpeg split".to_string())
            .spawn(move || {
                let reader: Box<dyn std::io::Read + Send> = match reader {
                    Some(reader) => Box::new(OwnReader(reader, Arc::clone(&read))),
                    None => Box::new(UnitReader(Arc::clone(&read))),
                };
                let outcome = split(reader, &read, &timed, &reading);
                let mut state = read.state();
                // Nothing that comes of a read after the split was done is a failure.
                if let Err(why) = outcome
                    && !state.cancelled
                    && !state.done
                {
                    state.failed = Some(why);
                }
                state.done = true;
                drop(state);
                (read.wake)();
            })
            .map_err(|_| cibucan::error::internal("the split's thread could not be started"))?;
        Ok(Split {
            shared,
            thread: (!own_reader).then_some(thread),
            timing,
        })
    }

    /// What to see of a kept clock that went back, and do about it.
    pub(crate) fn ending(&self) -> Ending {
        Ending(Arc::clone(&self.shared))
    }

    /// Whether the container's head was read: its outputs are then all there are.
    ///
    /// # Errors
    ///
    /// Why it could not be read.
    pub(crate) fn headed(&self) -> Result<bool, ProviderError> {
        self.check()?;
        Ok(self.shared.state().headed)
    }

    /// Whether more may come: its head not read yet, or an output not ended. One look, under one lock: the head
    /// may come between two looks at the count of outputs.
    pub(crate) fn reading(&self) -> bool {
        let state = self.shared.state();
        (!state.headed && !state.done)
            || !(state.done
                && state.failed.is_none()
                && state.outputs.iter().all(|(units, _)| units.is_empty()))
    }
}

/// What whoever runs a split sees of a jump back of a kept clock.
pub(crate) struct Ending(Arc<SplitShared>);

impl Ending {
    /// Whether the clock went back.
    pub(crate) fn went_back(&self) -> bool {
        self.0.state().went_back
    }

    /// Whether the split waits for its input, for what its tracks still have of before the jump. An input that has
    /// given nothing for `silent` is read no further.
    pub(crate) fn awaits(&self, silent: Duration) -> bool {
        let mut state = self.0.state();
        if state.done {
            return false;
        }
        match state.waiting {
            Some(since) if since.elapsed() >= silent => {
                state.done = true;
                drop(state);
                self.0.changed.notify_all();
                (self.0.wake)();
                false
            }
            waiting => waiting.is_some(),
        }
    }
}

/// The streams of `input` that `tracks` names, in the order of the split's outputs.
fn chosen(input: &format::context::Input, tracks: &Tracks) -> Result<Vec<usize>, String> {
    let usable = |stream: &format::stream::Stream<'_>| {
        !stream
            .disposition()
            .contains(format::stream::Disposition::ATTACHED_PIC)
    };
    let Tracks::Of { picture, sounds } = tracks else {
        let mut order: Vec<usize> = Vec::new();
        for kind in [media::Type::Video, media::Type::Audio] {
            if let Some(best) = input.streams().best(kind).filter(usable) {
                order.push(best.index());
            }
        }
        for stream in input.streams() {
            if !order.contains(&stream.index()) && usable(&stream) {
                order.push(stream.index());
            }
        }
        return Ok(order);
    };
    let of_kind = |kind: media::Type| -> Vec<usize> {
        input
            .streams()
            .filter(|stream| stream.parameters().medium() == kind && usable(stream))
            .map(|stream| stream.index())
            .collect()
    };
    // A first track that is not there is one the container has none of; a later one was meant.
    let numbered = |of: &[usize], number: u32, what: &str| match of.get(number as usize) {
        None if number > 0 => Err(format!("the input has no {what} track {number}")),
        found => Ok(found.copied()),
    };
    let heard = of_kind(media::Type::Audio);
    let heard = match sounds {
        Sounds::Every => heard,
        Sounds::Number(number) => numbered(&heard, *number, "sound")?.into_iter().collect(),
    };
    let pictures = of_kind(media::Type::Video);
    let picture = match picture {
        Some(number) => numbered(&pictures, *number, "picture")?,
        None => None,
    };
    Ok(picture.into_iter().chain(heard).collect())
}

/// The picture whose first says where an output told where it begins does, with its time base: the one taken, else
/// the input's main one, which every other conversion of it goes by.
fn anchoring(input: &format::context::Input, order: &[usize]) -> Option<(usize, Rational)> {
    let picture = |stream: &format::stream::Stream<'_>| {
        stream.parameters().medium() == media::Type::Video
            && !stream
                .disposition()
                .contains(format::stream::Disposition::ATTACHED_PIC)
    };
    order
        .first()
        .and_then(|index| input.stream(*index))
        .filter(picture)
        .or_else(|| input.streams().best(media::Type::Video).filter(picture))
        .map(|stream| (stream.index(), stream.time_base()))
}

/// Reads the next packet of `input`; `None` at its end, or when the split was dropped.
fn next_packet(
    input: &mut raw::IoInput,
    shared: &SplitShared,
    timing: &Mutex<Timing>,
    damaged: bool,
) -> Result<Option<Packet>, String> {
    let _doing = super::watch::doing(|| "split: reading the container".to_string());
    let mut failed = 0;
    loop {
        let mut packet = Packet::empty();
        let read = timing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .time(|| packet.read(input));
        match read {
            Ok(()) => return Ok(Some(packet)),
            Err(ffmpeg::Error::Eof) => return Ok(None),
            Err(error) if again(&error) => {}
            Err(error) => {
                if shared.state().cancelled {
                    return Ok(None);
                }
                failed += 1;
                if !damaged || failed > FAILED_READS {
                    return Err(format!("the container could not be read on: {error}"));
                }
            }
        }
    }
}

/// What a container is opened with for `reading`.
pub(super) fn options_of(reading: &Reading) -> Dictionary<'static> {
    let mut options = Dictionary::new();
    options.set(
        "fflags",
        if reading.damaged {
            "+genpts+discardcorrupt"
        } else {
            "+genpts"
        },
    );
    if let Some(look) = reading.look {
        options.set("analyzeduration", &look.to_string());
        options.set("probesize", &look.to_string());
    }
    if reading.live {
        options.set("fpsprobesize", crate::arguments::RATE_PICTURES);
    }
    options
}

fn split(
    reader: Box<dyn std::io::Read + Send>,
    shared: &Arc<SplitShared>,
    timing: &Mutex<Timing>,
    reading: &Reading,
) -> Result<(), String> {
    let options = options_of(reading);
    let (mut input, order) = match reading.tracks {
        Tracks::Text(number) => super::subtitles::alone(reader, options, number)?,
        _ => {
            let input = raw::input_from(reader, options)
                .map_err(|why| format!("the container could not be read: {why}"))?;
            let order = chosen(&input, &reading.tracks)?;
            (input, order)
        }
    };
    let count = input.nb_streams() as usize;
    let mut places = alloc::vec![None; count];
    let mut bases = alloc::vec![Rational(1, 90_000); count];
    let mut framed = alloc::vec![false; count];
    // The sound that primes a decoder, in the stream's ticks.
    let mut primed = alloc::vec![0; count];
    // How long a frame of sound lasts, in the stream's ticks; 0 where the stream does not say, and for a picture.
    let mut lasts = alloc::vec![0; count];
    for (place, index) in order.iter().enumerate() {
        let stream = input.stream(*index).ok_or("a stream went away")?;
        places[*index] = Some(place);
        bases[*index] = stream.time_base();
        framed[*index] = framed_aac(&stream.parameters());
        let rate = i32::try_from(raw::shape_of(&stream.parameters()).rate).unwrap_or(0);
        if rate > 0 {
            primed[*index] =
                raw::priming_of(&stream.parameters()).rescale(Rational(1, rate), bases[*index]);
            lasts[*index] = raw::frame_samples_of(&stream.parameters())
                .rescale(Rational(1, rate), bases[*index]);
        }
    }
    // Framed AAC is handed on bare, its headers skipped, with the setup its first frame says: the container's own
    // word is of the sound decoded, whose rate may be twice the frames'.
    let mut said: Vec<Option<[u8; 2]>> = alloc::vec![None; count];
    let mut early: VecDeque<Packet> = VecDeque::new();
    while early.len() < EARLY
        && (framed.iter().zip(&said)).any(|(framed, said)| *framed && said.is_none())
    {
        let Some(packet) = next_packet(&mut input, shared, timing, reading.damaged)? else {
            break;
        };
        let of = packet.stream();
        if framed.get(of) == Some(&true) && said[of].is_none() {
            said[of] = packet.data().and_then(unframed).map(|(_, setup)| setup);
        }
        early.push_back(packet);
    }
    let mut outputs = Vec::new();
    for index in &order {
        let stream = input.stream(*index).ok_or("a stream went away")?;
        outputs.push((VecDeque::new(), describe_stream(&stream, said[*index])));
    }
    // One clock for every track, counted in the main picture's time base where there is one.
    let first = order.first().and_then(|index| input.stream(*index));
    let picture = first
        .as_ref()
        .is_some_and(|stream| stream.parameters().medium() == media::Type::Video);
    let base = first
        .filter(|_| picture)
        .map_or(Rational(1, 90_000), |stream| stream.time_base());
    let mut timeline = Timeline::new(reading.clock, base, outputs.len());
    let anchored = matches!(reading.clock, Clock::Began(_));
    let by_shown = (reading.shown || anchored) && picture;
    // Pictures before one a decoder can begin at, while the clock is to begin with what is shown first.
    let mut leading = by_shown && matches!(reading.clock, Clock::Counted | Clock::Began(_));
    let mut led = 0;
    // When the picture the clock begins with is shown: one after it that is shown before it needs what came before
    // the stream was joined, and cannot be decoded.
    let mut begins_at: Option<i64> = None;
    let stamped = input.format().name() == "mpegts";
    let mut turn = (!stamped).then_some(0);
    // Where the output is told where it begins, the first picture a decoder can begin at says how far every track is
    // moved, a picture that is not taken too. Sound before it is held; pictures before it are of no use.
    let anchor = anchored.then(|| anchoring(&input, &order)).flatten();
    if let Some((anchor, anchor_base)) = anchor {
        let mut held: VecDeque<Packet> = VecDeque::new();
        let (mut pictures, mut heard_from) = (0, None);
        while held.len() < HELD_FOR_A_PICTURE {
            let packet = match early.pop_front() {
                Some(packet) => packet,
                None => match next_packet(&mut input, shared, timing, reading.damaged)? {
                    Some(packet) => packet,
                    None => break,
                },
            };
            let of = packet.stream();
            if of != anchor && places.get(of).copied().flatten().is_none() {
                continue;
            }
            let decoded = packet.dts().or(packet.pts());
            turn = turn.or(decoded.map(|at| if at < -90_000 { TURN } else { 0 }));
            if of == anchor {
                pictures += 1;
                if packet.is_key() || pictures > LEADING {
                    if let Some(shown) = packet.pts().or(packet.dts()) {
                        timeline.begins(shown + turn.unwrap_or(0), 0, anchor_base);
                    }
                    led = pictures - 1;
                    held.push_back(packet);
                    break;
                }
                // Left out here as it would be below.
                continue;
            }
            let at = decoded.map(|at| at.rescale(bases[of], Rational(1, 1)));
            heard_from = heard_from.or(at);
            held.push_back(packet);
            // A picture that is listed and never sent holds the sound no longer than this.
            if pictures == 0
                && at
                    .zip(heard_from)
                    .is_some_and(|(at, from)| at - from > PICTURE_WAIT_SECONDS)
            {
                break;
            }
        }
        held.append(&mut early);
        early = held;
    }
    {
        let mut state = shared.state();
        state.outputs = outputs;
        state.headed = true;
    }
    (shared.wake)();
    // When each track was last given a packet, in the clock's ticks; the jump back of a kept clock once it is met,
    // and how long the input has been waited for since.
    let mut gave: Vec<Option<i64>> = alloc::vec![None; order.len()];
    let mut jump: Option<Jump> = None;
    let mut waited = Duration::ZERO;
    // When the sound that follows each track's last frame is due, on the input's own clock.
    let mut follows: Vec<Option<i64>> = alloc::vec![None; count];
    loop {
        let packet = match early.pop_front() {
            Some(packet) => Some(packet),
            None if jump.is_none() => next_packet(&mut input, shared, timing, reading.damaged)?,
            None => {
                let since = Instant::now();
                shared.state().waiting = Some(since);
                let packet = next_packet(&mut input, shared, timing, reading.damaged);
                waited += since.elapsed();
                let mut state = shared.state();
                state.waiting = None;
                // Read no further: it was silent, or has trickled for as long as tracks may be apart.
                if state.done || waited >= APART {
                    return Ok(());
                }
                drop(state);
                packet?
            }
        };
        let Some(mut packet) = packet else {
            return Ok(());
        };
        let of = packet.stream();
        let Some(Some(place)) = places.get(of).copied() else {
            continue;
        };
        if framed[of] {
            match packet.data().and_then(adts_header) {
                Some(header) => {
                    raw::skip_front(&mut packet, header);
                }
                // Not a frame, where the others are: a broadcast's damage.
                None if said[of].is_some() => continue,
                None => {}
            }
        }
        // Frames after the first in one of a transport stream's packets have no time of their own. The libraries give
        // them one by their length, which they may not know yet when the look at the input was short.
        if lasts[of] > 0 {
            if packet.pts().is_none()
                && packet.dts().is_none()
                && let Some(at) = follows[of]
            {
                packet.set_pts(Some(at));
                packet.set_dts(Some(at));
                packet.set_duration(lasts[of]);
            }
            follows[of] = packet.dts().or(packet.pts()).map(|at| at + lasts[of]);
        }
        // The libraries put the last minute before a stream's clock is at zero again below zero, where an output that
        // keeps the clock has no place for it: it is put where the stream says.
        let decoded = packet.dts().or(packet.pts());
        turn = turn.or(decoded.map(|at| if at < -90_000 { TURN } else { 0 }));
        if let Some(turn) = turn.filter(|turn| *turn != 0) {
            packet.set_pts(packet.pts().map(|shown| shown + turn));
            packet.set_dts(packet.dts().map(|decoded| decoded + turn));
        }
        if leading && place == 0 {
            led += 1;
            if packet.is_key() || led > LEADING {
                leading = false;
                begins_at = packet.pts().filter(|_| packet.is_key());
            } else {
                continue;
            }
        } else if place == 0
            && let Some(begins) = begins_at
        {
            if packet.is_key() {
                begins_at = None;
            } else if packet.pts().is_some_and(|shown| shown < begins) {
                continue;
            }
        }
        // Where the clock jumps, pictures sent after the first over it are shown before it: once begun, they are placed
        // in the order they are sent in.
        let decoded = packet.dts().or(packet.pts());
        let decoded = decoded.map(|at| at.rescale(bases[of], base));
        if let Some(jump) = &mut jump {
            match jump.side(place, decoded, gave[place]) {
                Side::Before => {}
                Side::Over => continue,
                Side::Read => return Ok(()),
            }
        }
        let at = if by_shown && place == 0 && !timeline.begun() {
            packet.pts().or(packet.dts())
        } else {
            packet.dts().or(packet.pts())
        };
        // What is of before a jump of a kept clock is where the input has it.
        if jump.is_none()
            && let Some(at) = at
        {
            timeline.begins(packet.pts().unwrap_or(at), primed[of], bases[of]);
            let moved = match timeline.place(place, at, bases[of]) {
                Ok(placed) => placed - at,
                Err(WentBack) => {
                    let over = decoded.unwrap_or_else(|| at.rescale(bases[of], base));
                    let met = Jump::new(place, over, &gave, base);
                    shared.state().went_back = true;
                    if met.all_came() {
                        return Ok(());
                    }
                    jump = Some(met);
                    continue;
                }
            };
            if moved != 0 {
                packet.set_pts(packet.pts().map(|shown| shown + moved));
                packet.set_dts(packet.dts().map(|decoded| decoded + moved));
            }
        }
        let Some(unit) = raw::packet_unit(&mut packet) else {
            continue;
        };
        let mut state = shared.state();
        while state.queued >= SPLIT_OUT && !state.cancelled && !state.done {
            state = shared
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if state.cancelled || state.done {
            return Ok(());
        }
        gave[place] = decoded.or(gave[place]);
        state.outputs[place].0.push_back(unit);
        state.queued += 1;
        drop(state);
        (shared.wake)();
    }
}

/// What an AAC frame as it is broadcast (ADTS) says of itself: how long its header is, and what a container that
/// is told once is told (the two bytes of an AudioSpecificConfig). `None` for what is not such a frame, or one
/// whose channels only a longer description gives.
fn unframed(frame: &[u8]) -> Option<(usize, [u8; 2])> {
    let header = adts_header(frame)?;
    if frame.len() <= header {
        return None;
    }
    let object = u16::from(frame[2] >> 6) + 1;
    let rate = u16::from(frame[2] >> 2) & 0xF;
    let channels = u16::from(frame[2] & 1) << 2 | u16::from(frame[3] >> 6);
    if channels == 0 || usize::from(rate) >= AAC_RATES.len() {
        return None;
    }
    let told = object << 11 | rate << 7 | channels << 3;
    Some((header, told.to_be_bytes()))
}

/// The rates AAC numbers, by their index.
const AAC_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

/// Whether `parameters` are of AAC framed as ADTS (a transport stream's), which has no setup of its own.
fn framed_aac(parameters: &codec::Parameters) -> bool {
    parameters.id() == codec::Id::AAC && raw::setup_of(parameters).is_empty()
}

/// The setup AAC carries in MP4 and Matroska (an AudioSpecificConfig), for framed AAC: what the containers that
/// say a codec's setup up front need, and what a decoder takes.
fn aac_setup(parameters: &codec::Parameters) -> Vec<u8> {
    let shape = raw::shape_of(parameters);
    let kind = match raw::profile_of(parameters) {
        profile @ 0..=3 => profile + 1,
        _ => 2,
    } as u8;
    let rate = AAC_RATES
        .iter()
        .position(|rate| *rate == shape.rate)
        .unwrap_or(3) as u8;
    let channels = shape.channels.min(7) as u8;
    alloc::vec![
        (kind << 3) | (rate >> 1),
        ((rate & 1) << 7) | (channels << 3)
    ]
}

/// How long the ADTS header that begins `bytes` is, if one does.
fn adts_header(bytes: &[u8]) -> Option<usize> {
    match bytes {
        [0xFF, second, ..] if second & 0xF6 == 0xF0 => Some(if second & 1 == 1 { 7 } else { 9 }),
        _ => None,
    }
}

/// Pictures a second beyond which a stream's word is not believed.
const MOST_PICTURES_A_SECOND: u32 = 1000;

/// The description of `stream`, whose setup is what its first frame `said` where its frames say it.
fn describe_stream(stream: &format::stream::Stream<'_>, said: Option<[u8; 2]>) -> Map {
    let parameters = stream.parameters();
    let shape = raw::shape_of(&parameters);
    let picture = parameters.medium() == media::Type::Video;
    // The average is counted from the packets the container's head was read with, and a short or cut file makes
    // it a little off (24.735 for 25); the stream's own rate is exact when the stream is steady, and the average
    // is near it then. A rate of the stream's far from the average (a field rate) is not taken, nor one alone: a
    // head read before any picture came (a minute of sound first) guesses the time base, 90,000 a second.
    let milli = |rate: Rational| {
        (rate.denominator() > 0 && rate.numerator() > 0)
            .then(|| {
                u32::try_from(i64::from(rate.numerator()) * 1000 / i64::from(rate.denominator()))
                    .ok()
            })
            .flatten()
            .filter(|milli| (1..=MOST_PICTURES_A_SECOND * 1000).contains(milli))
    };
    let (average, steady) = (milli(stream.avg_frame_rate()), milli(stream.rate()));
    let frame_rate = picture
        .then(|| match (average, steady) {
            (Some(average), Some(steady)) if average.abs_diff(steady) * 20 <= steady => {
                Some(steady)
            }
            (average, _) => average,
        })
        .flatten();
    let setup = if let Some(said) = said {
        said.to_vec()
    } else if framed_aac(&parameters) {
        aac_setup(&parameters)
    } else {
        raw::setup_of(&parameters)
    };
    let mut packets = PacketDescription {
        codec: parameters.id().name().to_string(),
        medium: match parameters.medium() {
            media::Type::Video => medium::PICTURE.to_string(),
            media::Type::Audio => medium::SOUND.to_string(),
            media::Type::Subtitle => "text".to_string(),
            _ => "data".to_string(),
        },
        time_base: time_base_of(stream.time_base()),
        setup: (!setup.is_empty()).then(|| Bytes::from(setup)),
        track: u32::try_from(stream.index()).ok(),
        // A head read before any picture came says no size: 0 is not one.
        width: picture.then_some(shape.width).filter(|width| *width > 0),
        height: picture.then_some(shape.height).filter(|height| *height > 0),
        layout: None,
        frame_rate,
        sample_rate: (!picture && shape.rate > 0).then_some(shape.rate),
        channels: (!picture && shape.channels > 0).then_some(shape.channels),
        bit_rate: (shape.bit_rate > 0).then_some(shape.bit_rate),
        language: stream.metadata().get("language").map(str::to_string),
        pixel_aspect: picture
            .then(|| raw::stream_pixel_aspect(stream))
            .flatten()
            .map(|(width, height)| PixelAspect { width, height }),
        rotation: picture.then(|| raw::stream_rotation(stream)).flatten(),
        alone: raw::intra_only(parameters.id()).then_some(true),
        ..PacketDescription::default()
    };
    super::subtitles::said_of_track(stream, &mut packets);
    framed(&mut packets, false);
    if picture {
        Colour::of_parameters(&parameters).into_packets(&mut packets);
    }
    packets.to_map()
}

/// Says how `packets` of H.264 or HEVC are framed: what their setup decides; else, from an encoder of the
/// libraries (`encoded`), start codes, which is what every one of them writes.
fn framed(packets: &mut PacketDescription, encoded: bool) {
    let found = framing::of_setup(&packets.codec, packets.setup.as_ref().map(AsRef::as_ref));
    let (framing, length_size) = match found {
        Some(found) => found,
        None if encoded && matches!(packets.codec.as_str(), "h264" | "hevc") => {
            (framing::ANNEX_B, None)
        }
        None => return,
    };
    packets.framing = Some(framing.to_string());
    packets.length_size = length_size;
}

impl Part for Split {
    fn state(&self) -> String {
        let state = self.shared.state();
        format!(
            "in {} ended {} queued {} outs {:?} done {} failed {:?}",
            state.input.len(),
            state.input_ended,
            state.queued,
            state
                .outputs
                .iter()
                .map(|(units, _)| units.len())
                .collect::<Vec<_>>(),
            state.done,
            state.failed
        )
    }

    fn described(&mut self, _input: u32, _description: &Map) -> Result<(), ProviderError> {
        Ok(())
    }

    fn put(&mut self, _input: u32, unit: Unit) -> Result<Option<Unit>, ProviderError> {
        let mut state = self.shared.state();
        if let Some(why) = &state.failed {
            return Err(cibucan::error::bad_value(why));
        }
        if state.input.len() >= SPLIT_IN {
            return Ok(Some(unit));
        }
        state.input.push_back(unit);
        drop(state);
        self.shared.changed.notify_all();
        Ok(None)
    }

    fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
        self.shared.state().input_ended = true;
        self.shared.changed.notify_all();
        Ok(())
    }

    fn outputs(&self) -> u32 {
        let state = self.shared.state();
        u32::try_from(state.outputs.len()).unwrap_or(u32::MAX)
    }

    fn take(&mut self, output: u32) -> Result<Option<Unit>, ProviderError> {
        let mut state = self.shared.state();
        let unit = state
            .outputs
            .get_mut(output as usize)
            .and_then(|(units, _)| units.pop_front());
        if unit.is_some() {
            state.queued -= 1;
            drop(state);
            self.shared.changed.notify_all();
            return Ok(unit);
        }
        if let Some(why) = &state.failed {
            return Err(cibucan::error::bad_value(why));
        }
        Ok(None)
    }

    fn check(&self) -> Result<(), ProviderError> {
        match &self.shared.state().failed {
            Some(why) => Err(cibucan::error::bad_value(why)),
            None => Ok(()),
        }
    }

    fn ended(&self, output: u32) -> bool {
        let state = self.shared.state();
        state.done
            && state.failed.is_none()
            && state
                .outputs
                .get(output as usize)
                .is_none_or(|(units, _)| units.is_empty())
    }

    fn describe(&self, output: u32) -> Option<Map> {
        let state = self.shared.state();
        state
            .outputs
            .get(output as usize)
            .map(|(_, description)| description.clone())
    }

    fn timings(&self) -> Vec<Timing> {
        alloc::vec![
            self.timing
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        ]
    }
}

impl Drop for Split {
    fn drop(&mut self) {
        {
            let mut state = self.shared.state();
            state.cancelled = true;
            state.input.clear();
            for (units, _) in &mut state.outputs {
                units.clear();
            }
        }
        self.shared.changed.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let mut state = self.shared.state();
        for (units, _) in &mut state.outputs {
            units.clear();
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Decode: packets to pictures or sound, in memory or on a device.

enum Decoder {
    Picture(decoder::Video),
    Sound(decoder::Audio),
}

/// Packets a decoder that passes damage over takes without giving anything before the run fails: a live input has no
/// end to say it at.
const NOTHING: u64 = 600;

/// Packets kept since the last one a decoder can begin at, to give a decoder in memory if the device fails.
const KEPT: usize = 600;

/// Packets a decoder of the system's takes without giving a picture before FFmpeg's own is given them: more than any
/// holds back, and fewer than are kept.
const SYSTEM_PROVEN: usize = 150;

/// Decode, in memory or on a device; on a device that fails it decodes on in memory from the last place a decoder
/// can begin at, dropping what was already given.
pub(crate) struct Decode {
    device: Option<(Arc<raw::Device>, String)>,
    /// Decoders of the system's tried first, quietly, by name; FFmpeg's own after.
    system: Vec<String>,
    /// The input comes as it is made: a picture held back is a picture's time waited.
    live: bool,
    /// The decoder open is one of the system's and has given nothing yet: some open where the machine has none and
    /// refuse the first packet, so what it is given is kept for FFmpeg's own until it gives a picture.
    unproven: bool,
    /// What a decoder in memory refuses is a stream's damage, and is passed over.
    damaged: bool,
    /// How many packets were refused, the last with why.
    refused: (u64, String),
    /// Where the next frame is taken to be when it does not say.
    next: Option<i64>,
    packets: Option<PacketDescription>,
    time_base: Rational,
    decoder: Option<Decoder>,
    picture: frame::Video,
    sound: frame::Audio,
    packer: Packer,
    out: VecDeque<Unit>,
    kept: VecDeque<Unit>,
    given: Option<i64>,
    fell_back: Option<String>,
    eof: bool,
    finished: bool,
    telling: Telling,
    /// What the last frame said of itself, and whether any frame was interlaced (a flow is, once one is).
    key: Option<([i64; 9], bool)>,
    interlaced: bool,
    /// Packets were lost before this place: what comes is dropped until a packet it can begin at.
    lost: bool,
    /// Asked to give what it holds: its end was sent, and it takes packets again once it gave every picture.
    giving: bool,
    asks: Vec<Ask>,
    /// Packets kept at most for a decoder in memory.
    pub(crate) kept_limit: usize,
    /// A test's device that fails at this packet.
    #[cfg(test)]
    pub(crate) fail_at: Option<u64>,
    /// A test's decoder of the system's that takes every packet and gives nothing.
    #[cfg(test)]
    pub(crate) mute_system: bool,
    /// Packets sent to the decoder.
    sent: u64,
    /// Whether every packet since the last place to begin at is kept.
    kept_whole: bool,
    /// The next unit given says the packets lost before it.
    gap_next: bool,
    timing: Timing,
    copying: Timing,
}

impl Decode {
    /// A decoder; on `device` (the device and the libraries' name for its kind) when given.
    pub(crate) fn new(device: Option<(Arc<raw::Device>, String)>) -> Decode {
        Decode {
            device,
            system: Vec::new(),
            live: false,
            unproven: false,
            damaged: false,
            refused: (0, String::new()),
            next: None,
            packets: None,
            time_base: Rational(1, 1),
            decoder: None,
            picture: frame::Video::empty(),
            sound: frame::Audio::empty(),
            packer: Packer::new(),
            out: VecDeque::with_capacity(ROOM),
            kept: VecDeque::with_capacity(64),
            given: None,
            fell_back: None,
            eof: false,
            finished: false,
            telling: Telling::default(),
            key: None,
            interlaced: false,
            lost: false,
            giving: false,
            asks: Vec::new(),
            kept_limit: KEPT,
            #[cfg(test)]
            fail_at: None,
            #[cfg(test)]
            mute_system: false,
            sent: 0,
            kept_whole: true,
            gap_next: false,
            timing: Timing::new("decode"),
            copying: Timing::new("copy"),
        }
    }

    /// A decoder in memory that tries the system's decoders of `names` first, quietly, for the codec they decode.
    pub(crate) fn trying_system(names: &[&str]) -> Decode {
        Decode {
            system: names.iter().map(ToString::to_string).collect(),
            ..Decode::new(None)
        }
    }

    /// The same decoder, of an input that comes as it is made when `live`: its pictures are held back little.
    pub(crate) fn live(mut self, live: bool) -> Decode {
        self.live = live;
        self
    }

    /// The threads of the open decoder.
    #[cfg(test)]
    pub(crate) fn threads(&self) -> Option<usize> {
        match &self.decoder {
            Some(Decoder::Picture(decoder)) => Some(decoder.threading().count),
            Some(Decoder::Sound(decoder)) => Some(decoder.threading().count),
            None => None,
        }
    }

    /// The same decoder, which passes over what a broadcast damaged: it goes on from the next packet it can read,
    /// and fails only when it could read none.
    pub(crate) fn over_damage(mut self) -> Decode {
        self.damaged = true;
        self
    }

    /// Whether what the decoder refuses now is passed over: in memory, there is no other to go on with.
    fn passes_over(&mut self, why: &ffmpeg::Error) -> bool {
        let passes =
            self.damaged && !self.unproven && (self.device.is_none() || self.fell_back.is_some());
        if passes {
            self.refused.0 += 1;
            self.refused.1 = why.to_string();
        }
        passes
    }

    /// The end of a decoder that passes damage over: one that read nothing of what it was given failed.
    fn check_read(&self) -> Result<(), ProviderError> {
        if !self.damaged || self.sent + self.refused.0 == 0 || self.given.is_some() {
            return Ok(());
        }
        let why = match self.refused.1.as_str() {
            "" => "the decoder found nothing in it",
            why => why,
        };
        Err(cibucan::error::bad_value(&format!(
            "nothing of a track could be decoded: {why}"
        )))
    }

    /// Fails a decoder that passes damage over and has given nothing after [`NOTHING`] packets: a live input has no
    /// end to say it at.
    fn fail_a_silent_track(&self) -> Result<(), ProviderError> {
        let alone = self.device.is_none() || self.fell_back.is_some();
        if alone && !self.unproven && self.sent + self.refused.0 >= NOTHING {
            return self.check_read();
        }
        Ok(())
    }

    /// How long the frame just decoded lasts, in ticks: a picture by the rate the stream states, sound by its
    /// samples.
    fn lasts(&self, picture: bool) -> i64 {
        let lasts = if picture {
            let rate = self.packets.as_ref().and_then(|packets| packets.frame_rate);
            let rate = rate
                .and_then(|rate| i32::try_from(rate).ok())
                .filter(|rate| *rate > 0);
            1i64.rescale(Rational(1000, rate.unwrap_or(30_000)), self.time_base)
        } else {
            let rate = i32::try_from(self.sound.rate()).unwrap_or(48_000).max(1);
            (self.sound.samples() as i64).rescale(Rational(1, rate), self.time_base)
        };
        lasts.max(1)
    }

    /// Why the device was left, when it was.
    pub(crate) fn fell_back(&self) -> Option<&str> {
        self.fell_back.as_deref()
    }

    fn open(&mut self, on_device: bool) -> Result<(), ProviderError> {
        let packets = self.packets.as_ref().ok_or_else(|| {
            cibucan::error::bad_value("a decoder was given packets it was not told of")
        })?;
        let id = id_of(&packets.codec).ok_or_else(|| {
            cibucan::error::unsupported(&format!("no decoder for `{}` here", packets.codec))
        })?;
        let picture = packets.medium == medium::PICTURE;
        if !picture && packets.medium != medium::SOUND {
            return Err(cibucan::error::unsupported(&format!(
                "a decoder takes pictures and sound, not a track of {} (`{}`)",
                packets.medium, packets.codec
            )));
        }
        let setup = packets.setup.as_ref().map_or(&[][..], AsRef::as_ref);
        let parameters = raw::parameters_of(
            id,
            picture.then(|| (packets.width.unwrap_or(0), packets.height.unwrap_or(0))),
            (!picture).then(|| {
                (
                    packets.sample_rate.unwrap_or(0),
                    packets.channels.unwrap_or(2),
                )
            }),
            setup,
        )
        .map_err(|why| failed("a decoder's setup", why))?;
        if !on_device && picture {
            for name in &self.system {
                let Some(found) = decoder::find_by_name(name).filter(|found| found.id() == id)
                else {
                    continue;
                };
                let Ok(context) = codec::Context::from_parameters(parameters.clone()) else {
                    continue;
                };
                let mut made = context.decoder();
                made.set_packet_time_base(self.time_base);
                if let Some(opened) = quietly(|| made.open_as(found).ok()?.video().ok()) {
                    told(&format!("the picture is decoded by `{name}`"));
                    self.decoder = Some(Decoder::Picture(opened));
                    self.unproven = true;
                    return Ok(());
                }
            }
        }
        let mut context =
            codec::Context::from_parameters(parameters).map_err(|why| failed("a decoder", why))?;
        // Sound gains nothing from threads. A picture from an input that is all there has as many as FFmpeg takes by
        // itself; a live one's few, since each frame thread gives its picture one later.
        let count = match (picture, self.live) {
            (false, _) => 1,
            (true, false) => 0,
            (true, true) => crate::arguments::live_threads(packets.width, packets.height),
        };
        context.set_threading(ffmpeg::threading::Config {
            kind: ffmpeg::threading::Type::Frame,
            count,
        });
        let mut made = context.decoder();
        made.set_packet_time_base(self.time_base);
        let codec = decoder::find(id).ok_or_else(|| {
            cibucan::error::unsupported(&format!("no decoder for `{}` here", packets.codec))
        })?;
        if on_device && let Some((device, _)) = &self.device {
            let surface = device.decodes(&codec).ok_or_else(|| {
                cibucan::error::unsupported(&format!(
                    "the device does not decode `{}`",
                    packets.codec
                ))
            })?;
            raw::decode_on(&mut made, device, surface, 16);
        }
        let opened = made
            .open_as(codec)
            .map_err(|why| failed("the decoder did not open", why))?;
        self.decoder = Some(if picture {
            Decoder::Picture(opened.video().map_err(|why| failed("a decoder", why))?)
        } else {
            Decoder::Sound(opened.audio().map_err(|why| failed("a decoder", why))?)
        });
        Ok(())
    }

    /// Leaves the device, or a decoder of the system's that gave nothing: FFmpeg's own decoder in memory, given the
    /// packets since the last place it can begin at, and told the end when that was already sent.
    fn fall_back(&mut self, why: &ffmpeg::Error) -> Result<(), ProviderError> {
        if core::mem::take(&mut self.unproven) {
            told(&format!("the system's decoder gave nothing: {why}"));
            self.system.clear();
        } else if self.device.is_none() || self.fell_back.is_some() {
            return Err(failed("decoding", why));
        } else {
            self.fell_back = Some(why.to_string());
        }
        self.open(false)?;
        self.replay()?;
        if self.eof || self.giving {
            self.send_end()?;
        }
        Ok(())
    }

    /// Tells the decoder that no packet follows.
    fn send_end(&mut self) -> Result<(), ProviderError> {
        let sent = match self.decoder.as_mut() {
            Some(Decoder::Picture(decoder)) => decoder.send_eof(),
            Some(Decoder::Sound(decoder)) => decoder.send_eof(),
            None => return Ok(()),
        };
        match sent {
            Err(why) if self.unproven => self.fall_back(&why),
            sent => sent.map_err(|why| failed("the decoder's end", why)),
        }
    }

    /// Gives a decoder just opened the packets kept.
    fn replay(&mut self) -> Result<(), ProviderError> {
        if !self.kept_whole {
            // Not every packet since the last place to begin at was kept: what comes is dropped until the next,
            // and the first unit after says the gap.
            self.kept.clear();
            self.lost = true;
            self.gap_next = true;
            self.asks.push(Ask::new(0, request::KEY_FRAME));
            return Ok(());
        }
        let kept: Vec<Unit> = self.kept.drain(..).collect();
        for unit in kept {
            let packet = raw::packet_of(&unit);
            // Every packet goes in: a decoder that is full is emptied first, whatever room the part has.
            let mut tries = 0;
            while !self.send(&packet)? {
                self.drain_to(usize::MAX)?;
                tries += 1;
                if tries > 1000 {
                    return Err(cibucan::error::internal("the decoder took no packet again"));
                }
            }
            self.drain_to(usize::MAX)?;
        }
        Ok(())
    }

    fn send(&mut self, packet: &Packet) -> Result<bool, ProviderError> {
        #[cfg(test)]
        if self.fail_at == Some(self.sent) && self.fell_back.is_none() {
            self.fail_at = None;
            self.fall_back(&ffmpeg::Error::Bug)?;
            return Ok(false);
        }
        let sent = match self.decoder.as_mut() {
            Some(Decoder::Picture(decoder)) => self.timing.time(|| decoder.send_packet(packet)),
            Some(Decoder::Sound(decoder)) => self.timing.time(|| decoder.send_packet(packet)),
            None => return Err(cibucan::error::bad_value("the decoder is not open")),
        };
        match sent {
            Ok(()) => {
                self.sent += 1;
                Ok(true)
            }
            Err(error) if again(&error) => Ok(false),
            Err(error @ ffmpeg::Error::InvalidData) => {
                self.passes_over(&error);
                Ok(true)
            }
            Err(error) if self.passes_over(&error) => Ok(true),
            Err(error) => {
                self.fall_back(&error)?;
                Ok(false)
            }
        }
    }

    fn drain(&mut self) -> Result<(), ProviderError> {
        self.drain_to(ROOM)
    }

    /// Takes what the decoder has until `room` units wait.
    fn drain_to(&mut self, room: usize) -> Result<(), ProviderError> {
        let mut refused_now = 0;
        while self.out.len() < room && !self.finished {
            let received = match self.decoder.as_mut() {
                Some(Decoder::Picture(decoder)) => self
                    .timing
                    .time(|| decoder.receive_frame(&mut self.picture)),
                Some(Decoder::Sound(decoder)) => {
                    self.timing.time(|| decoder.receive_frame(&mut self.sound))
                }
                None => return Ok(()),
            };
            #[cfg(test)]
            if self.mute_system && self.unproven && received.is_ok() {
                continue;
            }
            match received {
                Ok(()) => {}
                Err(error) if again(&error) => return Ok(()),
                Err(why @ ffmpeg::Error::Eof) if self.unproven && self.sent > 0 => {
                    self.fall_back(&why)?;
                    continue;
                }
                // Damage at the beginning is no word on the decoder: its end is, if it comes with nothing given.
                Err(ffmpeg::Error::InvalidData) if self.unproven && self.damaged && !self.eof => {
                    return Ok(());
                }
                Err(ffmpeg::Error::Eof) if self.giving => {
                    // Everything held was given: the decoder is made ready for packets again.
                    self.giving = false;
                    match self.decoder.as_mut() {
                        Some(Decoder::Picture(decoder)) => decoder.flush(),
                        Some(Decoder::Sound(decoder)) => decoder.flush(),
                        None => {}
                    }
                    return Ok(());
                }
                Err(ffmpeg::Error::Eof) => {
                    self.finished = true;
                    return self.check_read();
                }
                Err(error) if self.passes_over(&error) => {
                    if !self.eof {
                        return Ok(());
                    }
                    // Nothing more is sent: what it still holds is asked for until its end, or until it is
                    // plainly not coming to one.
                    refused_now += 1;
                    if refused_now > KEPT {
                        self.finished = true;
                        return self.check_read();
                    }
                    continue;
                }
                Err(error) => {
                    self.fall_back(&error)?;
                    return Ok(());
                }
            }
            let picture = matches!(self.decoder, Some(Decoder::Picture(_)));
            let at = if picture {
                self.picture.timestamp()
            } else {
                self.sound.timestamp()
            };
            if !picture && (self.sound.samples() == 0 || self.sound.rate() == 0) {
                continue;
            }
            // A frame that does not say its time comes right after the last.
            let at = match (at, self.next) {
                (None, Some(next)) => {
                    if picture {
                        self.picture.set_pts(Some(next));
                    } else {
                        self.sound.set_pts(Some(next));
                    }
                    Some(next)
                }
                (None, None) if self.damaged => continue,
                (at, _) => at,
            };
            self.next = at.map(|at| at + self.lasts(picture));
            if self.fell_back.is_some()
                && let (Some(at), Some(given)) = (at, self.given)
                && at <= given
            {
                continue;
            }
            self.given = at.or(self.given);
            if core::mem::take(&mut self.unproven) {
                self.kept.clear();
            }
            // Each frame is compared with what was said: new parameters in the stream are a change, told before
            // the first unit of the new one.
            let unit = if picture {
                // The container's word on the shape of a pixel comes before the stream's, as `ffmpeg` has it.
                if let Some(aspect) = self
                    .packets
                    .as_ref()
                    .and_then(|packets| packets.pixel_aspect)
                {
                    raw::set_frame_pixel_aspect(&mut self.picture, (aspect.width, aspect.height));
                }
                let interlaced = self.interlaced || raw::is_interlaced(&self.picture);
                let key = (raw::picture_key(&self.picture), interlaced);
                if self.key != Some(key) {
                    self.key = Some(key);
                    self.interlaced = interlaced;
                    let surface = self.device.as_ref().map(|(_, kind)| surface_of(kind));
                    let surface = surface.as_deref();
                    let mut said = picture_description(
                        &self.picture,
                        self.time_base,
                        self.packets.as_ref().and_then(|packets| packets.frame_rate),
                        surface,
                    );
                    said.set("interlaced", interlaced);
                    let rotation = self.packets.as_ref().and_then(|packets| packets.rotation);
                    self.telling.say(turned(said, rotation), false);
                }
                raw::picture_unit(&mut self.picture)
            } else {
                let frame = if Packer::needed(&self.sound) {
                    self.packer.pack(&self.sound, self.time_base)?
                } else {
                    &mut self.sound
                };
                let key = (raw::sound_key(frame), false);
                if self.key != Some(key) {
                    self.key = Some(key);
                    self.telling
                        .say(sound_description(frame, self.time_base), false);
                }
                raw::sound_unit(frame)
            };
            let mut unit = unit
                .ok_or_else(|| cibucan::error::internal("a decoded frame does not fit a unit"))?;
            if core::mem::take(&mut self.gap_next) {
                unit.set_flags(unit.flags() | cibucan::unit::flags::GAP);
            }
            self.out.push_back(unit);
            self.telling.made();
        }
        Ok(())
    }
}

impl Part for Decode {
    fn state(&self) -> String {
        format!(
            "out {} eof {} finished {} giving {} lost {} sent {} open {}",
            self.out.len(),
            self.eof,
            self.finished,
            self.giving,
            self.lost,
            self.sent,
            self.decoder.is_some()
        )
    }

    fn described(&mut self, _input: u32, description: &Map) -> Result<(), ProviderError> {
        let packets = PacketDescription::of(description)
            .ok_or_else(|| cibucan::error::bad_value("a decoder takes packets"))?;
        if self.decoder.is_some() {
            // Open already: it goes on only with the same codec, set up the same way, on the same clock.
            let same = self.packets.as_ref().is_some_and(|now| {
                now.codec == packets.codec
                    && now.setup == packets.setup
                    && now.time_base == packets.time_base
            });
            return if same {
                Ok(())
            } else {
                Err(cibucan::error::unsupported(
                    "a decoder open on one codec's setup takes no other",
                ))
            };
        }
        self.time_base = rational_of(packets.time_base);
        self.packets = Some(packets);
        let on_device = self.device.is_some();
        match self.open(on_device) {
            Err(error) if on_device && cibucan::error::is_unsupported(&error) => {
                self.fell_back = Some(error.message().to_string());
                self.open(false)
            }
            other => other,
        }
    }

    fn put(&mut self, _input: u32, unit: Unit) -> Result<Option<Unit>, ProviderError> {
        self.drain()?;
        self.fail_a_silent_track()?;
        if self.out.len() >= ROOM || self.giving {
            return Ok(Some(unit));
        }
        let begins = unit.flags() & cibucan::unit::flags::BEGINS != 0;
        if unit.flags() & cibucan::unit::flags::GAP != 0 && !begins && !self.lost {
            // It lost its place: it asks what feeds it for a packet it can begin at, and waits for one.
            self.lost = true;
            self.asks.push(Ask::new(0, request::KEY_FRAME));
        }
        if self.lost {
            if !begins {
                drop(unit);
                return Ok(None);
            }
            self.lost = false;
        }
        let packet = raw::packet_of(&unit);
        if !self.send(&packet)? {
            self.drain()?;
            return Ok(Some(unit));
        }
        if self.unproven || (self.device.is_some() && self.fell_back.is_none()) {
            // One that gave nothing yet is left with every packet, not the last pictures alone.
            if unit.flags() & cibucan::unit::flags::BEGINS != 0 && !self.unproven {
                self.kept.clear();
                self.kept_whole = true;
            }
            if self.kept.len() < self.kept_limit {
                self.kept.push_back(unit);
            } else {
                // Keeping on would hold the whole stream: a replay from here would have a hole, so none is made.
                self.kept.clear();
                self.kept_whole = false;
            }
        }
        self.drain()?;
        // One of the system's that was given this many and gave nothing is not going to, and may never be told the
        // end: FFmpeg's own is given what was kept for it.
        if self.unproven && self.kept.len() >= SYSTEM_PROVEN {
            self.fall_back(&ffmpeg::Error::Other { errno: EAGAIN })?;
        }
        Ok(None)
    }

    fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
        if self.eof {
            return Ok(());
        }
        self.eof = true;
        if self.decoder.is_none() {
            self.finished = true;
            return Ok(());
        }
        self.send_end()?;
        self.drain()
    }

    fn take(&mut self, _output: u32) -> Result<Option<Unit>, ProviderError> {
        if self.out.is_empty() {
            self.drain()?;
        }
        let unit = self.out.pop_front();
        if unit.is_some() {
            self.telling.taken();
        }
        Ok(unit)
    }

    fn ended(&self, _output: u32) -> bool {
        self.finished && self.out.is_empty()
    }

    fn describe(&self, _output: u32) -> Option<Map> {
        self.telling.describe()
    }

    fn changes(&self, _output: u32) -> u64 {
        self.telling.changes()
    }

    fn asking(&mut self) -> Vec<Ask> {
        core::mem::take(&mut self.asks)
    }

    fn ask(&mut self, _output: u32, name: &str, _value: &Value) -> Result<(), ProviderError> {
        if name != cibucan::model::request::GIVE_HELD {
            return Err(cibucan::error::unsupported(
                "a request this decoder does not know",
            ));
        }
        if self.eof || self.giving {
            return Ok(());
        }
        if self.decoder.is_none() {
            return Ok(());
        }
        self.giving = true;
        self.send_end()?;
        self.drain()
    }

    fn gives_held(&self) -> bool {
        true
    }

    fn giving(&self) -> bool {
        self.giving || !self.out.is_empty()
    }

    fn timings(&self) -> Vec<Timing> {
        alloc::vec![self.timing.clone(), self.copying.clone()]
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Download: pictures on a device to memory.

/// Copies pictures off their device: the one copy a chain that leaves a device makes.
pub(crate) struct Download {
    out: VecDeque<Unit>,
    ended: bool,
    telling: Telling,
    input: Option<PictureDescription>,
    timing: Timing,
}

impl Download {
    pub(crate) fn new() -> Download {
        Download {
            out: VecDeque::with_capacity(ROOM),
            ended: false,
            telling: Telling::default(),
            input: None,
            timing: Timing::new("copy"),
        }
    }
}

impl Part for Download {
    fn described(&mut self, _input: u32, description: &Map) -> Result<(), ProviderError> {
        let mut picture = PictureDescription::of(description)
            .ok_or_else(|| cibucan::error::bad_value("a copy off a device takes pictures"))?;
        // Each picture is copied by the description it came under: a new one is taken at once, and told in its
        // place.
        self.input = Some(picture.clone());
        // In memory the picture is what is shown, and is no device's.
        let (width, height) = shown(&picture);
        picture.width = width;
        picture.height = height;
        picture.visible = None;
        picture.surface = None;
        picture.device = None;
        picture.readers = None;
        picture.held = None;
        self.telling.say(picture.to_map(), false);
        Ok(())
    }

    fn put(&mut self, _input: u32, unit: Unit) -> Result<Option<Unit>, ProviderError> {
        if self.out.len() >= ROOM {
            return Ok(Some(unit));
        }
        let Some(input) = &self.input else {
            return Err(cibucan::error::bad_value(
                "a copy was given a picture it was not told of",
            ));
        };
        if unit.buffer() != cibucan::unit::buffer::SURFACE {
            self.out.push_back(unit);
            self.telling.made();
            return Ok(None);
        }
        let format = pixel_of(&input.layout).unwrap_or(format::Pixel::NV12);
        let (width, height) = shown(input);
        let surface = raw::picture_of(unit, format, width, height)
            .ok_or_else(|| cibucan::error::bad_value("not a picture of this flow"))?;
        let mut memory = self
            .timing
            .time(|| raw::download(&surface))
            .map_err(|why| failed("a picture could not leave its device", why))?;
        let unit = raw::picture_unit(&mut memory)
            .ok_or_else(|| cibucan::error::internal("a copied picture does not fit a unit"))?;
        self.out.push_back(unit);
        self.telling.made();
        Ok(None)
    }

    fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
        self.ended = true;
        Ok(())
    }

    fn take(&mut self, _output: u32) -> Result<Option<Unit>, ProviderError> {
        let unit = self.out.pop_front();
        if unit.is_some() {
            self.telling.taken();
        }
        Ok(unit)
    }

    fn ended(&self, _output: u32) -> bool {
        self.ended && self.out.is_empty()
    }

    fn describe(&self, _output: u32) -> Option<Map> {
        self.telling.describe()
    }

    fn changes(&self, _output: u32) -> u64 {
        self.telling.changes()
    }

    fn timings(&self) -> Vec<Timing> {
        alloc::vec![self.timing.clone()]
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Filter: pictures or sound through a graph of the libraries' filters, made from the limits a stage holds.

/// The properties a picture filter holds, as limits name them.
pub mod picture_property {
    /// Width in pixels.
    pub const WIDTH: &str = "width";
    /// Height in pixels.
    pub const HEIGHT: &str = "height";
    /// The layout.
    pub const LAYOUT: &str = "layout";
    /// Pictures a second, in thousandths.
    pub const FRAME_RATE: &str = "frame_rate";
    /// Whether interlaced: held `exactly false`, it deinterlaces.
    pub const INTERLACED: &str = "interlaced";
    /// Degrees clockwise whoever shows the picture still turns it: held `exactly 0` (or `at_most 0`), the filter
    /// turns it.
    pub const ROTATION: &str = "rotation";
}

/// The properties a sound filter holds.
pub mod sound_property {
    /// Samples a second.
    pub const SAMPLE_RATE: &str = "sample_rate";
    /// Channels: fewer are mixed down.
    pub const CHANNELS: &str = "channels";
    /// The sample format's name.
    pub const FORMAT: &str = "format";
}

fn number(limit: &Limit) -> Option<u64> {
    u64::from_value(&limit.value).ok()
}

/// What `holds` makes of a number the source has (`None` when it does not say): an exact value always, an
/// at most only when the source is above it, so a limit of at most never raises. A source that does not say is
/// left as it is under at most.
fn held_value(holds: &[Limit], property: &str, source: Option<u64>) -> Option<u64> {
    use cibucan::model::compare;
    let of = |compare: &str| {
        holds
            .iter()
            .filter(|limit| limit.property == property && limit.compare == compare)
            .find_map(number)
    };
    if let Some(exact) = of(compare::EXACTLY) {
        return Some(exact);
    }
    of(compare::AT_MOST).filter(|most| source.is_some_and(|source| source > *most))
}

/// Pictures a second, in thousandths, that a filter holding `holds` makes of a source of `source`, when it changes
/// them.
pub(crate) fn held_rate(holds: &[Limit], source: Option<u32>) -> Option<u32> {
    held_value(holds, picture_property::FRAME_RATE, source.map(u64::from))
        .and_then(|rate| u32::try_from(rate).ok())
        .filter(|rate| *rate > 0)
}

/// How wide a pixel is once a picture of `from`, its pixels `aspect` (square when not said), is scaled to `to`:
/// the shape shown is the same, in numbers of sixteen bits.
fn shape_of(aspect: Option<(u32, u32)>, from: (u32, u32), to: (u32, u32)) -> (u32, u32) {
    let (across, down) = aspect.unwrap_or((1, 1));
    let mut wide = u128::from(across) * u128::from(from.0) * u128::from(to.1);
    let mut high = u128::from(down) * u128::from(from.1) * u128::from(to.0);
    let (mut a, mut b) = (wide, high);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    (wide, high) = (wide / a.max(1), high / a.max(1));
    while wide > 0xffff || high > 0xffff {
        (wide, high) = (wide.div_ceil(2), high.div_ceil(2));
    }
    (
        u32::try_from(wide).unwrap_or(1),
        u32::try_from(high).unwrap_or(1),
    )
}

/// Degrees clockwise a filter holding `holds` turns a picture whose description says `rotation`: all of it when a
/// limit holds the rotation to 0, else none. A limit to another turn is not one a filter makes.
pub(crate) fn turn_now(holds: &[Limit], rotation: Option<u32>) -> u32 {
    let rotation = rotation.unwrap_or(0) % 360;
    if rotation == 0 {
        return 0;
    }
    if held_value(holds, picture_property::ROTATION, Some(u64::from(rotation))) == Some(0) {
        rotation
    } else {
        0
    }
}

/// The libraries' graph that holds a picture to `holds`, from a picture of `width` by `height` at `rate` pictures
/// a second in thousandths (`None` when unknown), whose pixels are `aspect`, turned `turn` degrees clockwise first
/// ([`turn_now`]).
pub(crate) fn picture_graph(
    holds: &[Limit],
    width: u32,
    height: u32,
    rate: Option<u32>,
    aspect: Option<(u32, u32)>,
    turn: u32,
    multiples: Option<Sides>,
) -> String {
    use cibucan::model::compare;
    let mut steps: Vec<String> = Vec::new();
    fn held<'a>(holds: &'a [Limit], property: &'a str) -> impl Iterator<Item = &'a Limit> {
        holds.iter().filter(move |limit| limit.property == property)
    }
    if held(holds, picture_property::INTERLACED).any(|limit| {
        limit.compare == compare::EXACTLY && bool::from_value(&limit.value).ok() == Some(false)
    }) {
        let deinterlace = if filter::find("bwdif").is_some() {
            "bwdif=mode=send_frame:deint=interlaced"
        } else {
            "yadif=mode=send_frame:deint=interlaced"
        };
        steps.push(deinterlace.to_string());
    }
    // Turned before it is scaled: the limits on size are of the picture as it is then.
    let (width, height, aspect) = match turn {
        90 => {
            steps.push("transpose=clock".to_string());
            (height, width, aspect.map(|(across, down)| (down, across)))
        }
        180 => {
            steps.push("hflip,vflip".to_string());
            (width, height, aspect)
        }
        270 => {
            steps.push("transpose=cclock".to_string());
            (height, width, aspect.map(|(across, down)| (down, across)))
        }
        _ => (width, height, aspect),
    };
    let (mut most_w, mut most_h, mut exact_w, mut exact_h) = (None, None, None, None);
    for limit in held(holds, picture_property::WIDTH) {
        match limit.compare.as_str() {
            compare::AT_MOST => most_w = number(limit),
            compare::EXACTLY => exact_w = number(limit),
            _ => {}
        }
    }
    for limit in held(holds, picture_property::HEIGHT) {
        match limit.compare.as_str() {
            compare::AT_MOST => most_h = number(limit),
            compare::EXACTLY => exact_h = number(limit),
            _ => {}
        }
    }
    if exact_w.is_some() || exact_h.is_some() {
        steps.push(format!(
            "scale={}:{}",
            exact_w.map_or_else(|| "-2".to_string(), |w| w.to_string()),
            exact_h.map_or_else(|| "-2".to_string(), |h| h.to_string())
        ));
    } else if (most_w.is_some_and(|w| u64::from(width) > w)
        || most_h.is_some_and(|h| u64::from(height) > h))
        && let Some((across, down)) = aspect.filter(|(across, down)| across != down)
    {
        // Pixels that are not square: the shown shape is fitted within the limits, in square pixels.
        let shown_w = u128::from(width) * u128::from(across) / u128::from(down.max(1));
        let shown_h = u128::from(height);
        let bound_w = most_w.map_or(u128::MAX >> 64, u128::from);
        let bound_h = most_h.map_or(u128::MAX >> 64, u128::from);
        let (out_w, out_h) = if bound_w * shown_h <= bound_h * shown_w {
            let out_w = bound_w.min(shown_w);
            (out_w, shown_h * out_w / shown_w.max(1))
        } else {
            let out_h = bound_h.min(shown_h);
            (shown_w * out_h / shown_h.max(1), out_h)
        };
        match multiples.filter(|sides| sides.of > 2) {
            // The scaler says the pixels' shape, which whole multiples leave a little off square.
            Some(sides) => {
                let whole =
                    |side: u128| multiple(u32::try_from(side).unwrap_or(u32::MAX), sides.of);
                steps.push(format!(
                    "scale={}:{},{SHAPE_SAID}",
                    whole(out_w),
                    whole(out_h)
                ));
            }
            None => {
                let even = |side: u128| (side & !1).max(2);
                steps.push(format!("scale={}:{},setsar=1", even(out_w), even(out_h)));
            }
        }
    } else if most_w.is_some_and(|w| u64::from(width) > w)
        || most_h.is_some_and(|h| u64::from(height) > h)
    {
        let most = |most: Option<u64>| most.and_then(|most| u32::try_from(most).ok());
        let fitted = multiples.filter(|sides| sides.of > 2).and_then(|sides| {
            let asked = (most(most_w), most(most_h));
            fitted_to_multiples("scale", (width, height), asked, sides)
        });
        steps.push(fitted.unwrap_or_else(|| {
            format!(
                "scale={}:{}:force_original_aspect_ratio=decrease:force_divisible_by=2",
                most_w.unwrap_or(u64::from(width)),
                most_h.unwrap_or(u64::from(height))
            )
        }));
    } else if let Some(fitted) = multiples
        .and_then(|sides| fitted_to_multiples("scale", (width, height), (None, None), sides))
    {
        steps.push(fitted);
    }
    if let Some(milli) = held_rate(holds, rate) {
        steps.push(format!("fps={milli}/1000"));
    }
    for limit in held(holds, picture_property::LAYOUT) {
        if limit.compare == compare::EXACTLY
            && let Some(pixel) = String::from_value(&limit.value)
                .ok()
                .as_deref()
                .and_then(pixel_of)
            && let Some(described) = pixel.descriptor()
        {
            steps.push(format!("format={}", described.name()));
        }
    }
    if steps.is_empty() {
        "null".to_string()
    } else {
        steps.join(",")
    }
}

/// The graph that holds sound of `rate` samples a second and `channels` channels to `holds`: an exact value is
/// made, and an at most only lowers.
pub(crate) fn sound_graph(holds: &[Limit], rate: u32, channels: u32) -> String {
    let mut resample = Vec::new();
    let mut format = Vec::new();
    if let Some(rate) = held_value(holds, sound_property::SAMPLE_RATE, Some(u64::from(rate))) {
        resample.push(format!("aresample={rate}"));
    }
    if let Some(held) = held_value(holds, sound_property::CHANNELS, Some(u64::from(channels))) {
        let held = u32::try_from(held).unwrap_or(2).max(1);
        format.push(format!("channel_layouts={}", raw::layout_text(None, held)));
    }
    for limit in holds {
        if limit.property == sound_property::FORMAT
            && let Ok(name) = String::from_value(&limit.value)
        {
            let sample = sample_of(Some(name.as_str()), 0, false);
            format.push(format!("sample_fmts={}", sample.name()));
        }
    }
    let mut steps = resample;
    if !format.is_empty() {
        steps.push(format!("aformat={}", format.join(":")));
    }
    if steps.is_empty() {
        "anull".to_string()
    } else {
        steps.join(",")
    }
}

/// The size and pixel shape of the first pictures a filter gave.
#[derive(Debug, Clone, Copy)]
struct Size {
    width: u32,
    height: u32,
    aspect: Option<(u32, u32)>,
}

/// The steps that bring pictures of `width` by `height`, their pixels `aspect`, into `kept`: whole and in the shape
/// they are shown in, with black beside or above what that does not fill.
fn fitted_into(kept: Size, (width, height): (u32, u32), aspect: Option<(u32, u32)>) -> String {
    let (across, down) = aspect.unwrap_or((1, 1));
    let (kept_across, kept_down) = kept.aspect.unwrap_or((1, 1));
    // How wide the picture is for its height, in pixels of the kept shape, as a fraction.
    let wide = u128::from(width) * u128::from(across) * u128::from(kept_down);
    let high = u128::from(height) * u128::from(down.max(1)) * u128::from(kept_across.max(1));
    let (most_wide, most_high) = (u128::from(kept.width), u128::from(kept.height));
    let (inner_wide, inner_high) = if most_high * wide <= most_wide * high.max(1) {
        (most_high * wide / high.max(1), most_high)
    } else {
        (most_wide, most_wide * high / wide.max(1))
    };
    let inner_wide = ((inner_wide + 1) & !1).clamp(2, most_wide.max(2));
    // The black above is a multiple of four lines, so that each field stays the field it was.
    let inner_high = most_high - (most_high.saturating_sub(inner_high) / 8) * 8;
    format!(
        "scale={inner_wide}:{inner_high},pad={}:{}:{}:{},setsar={}",
        kept.width,
        kept.height,
        ((most_wide - inner_wide) / 2) & !1,
        (most_high - inner_high) / 2,
        kept.aspect
            .map_or_else(|| "0".to_string(), |(a, d)| format!("{a}/{d}"))
    )
}

/// Pictures or sound through a graph of filters.
pub(crate) struct Filter {
    picture: bool,
    holds: Vec<Limit>,
    /// The host's colour, for pictures that state none.
    fallback: Colour,
    /// What a picture's sides are held to, for the encoder they go to.
    multiples: Option<Sides>,
    /// Whether pictures of a new size are brought into the size of the first.
    keeps_size: bool,
    first: Option<Size>,
    input: Option<Map>,
    graph: Option<filter::Graph>,
    out: VecDeque<Unit>,
    picture_frame: frame::Video,
    sound_frame: frame::Audio,
    packer: Packer,
    finished: bool,
    flushed: bool,
    /// Captions of pictures put into a graph that gives fewer of them, each with when, in microseconds: the next
    /// picture given carries those of one that was dropped.
    captions: VecDeque<(i64, Vec<u8>)>,
    source_keys: VecDeque<i64>,
    filtered_rate: Option<u32>,
    /// When the last picture put into such a graph is shown, in microseconds.
    last_put: Option<i64>,
    /// What its output said, each from the unit it begins at.
    telling: Telling,
    /// The graph is new: its first frame says the output's description again, a change only if it differs.
    fresh: bool,
    timing: Timing,
    copying: Timing,
}

impl Filter {
    pub(crate) fn new(picture: bool, holds: Vec<Limit>, fallback: Colour) -> Filter {
        Filter {
            picture,
            holds,
            fallback,
            multiples: None,
            keeps_size: false,
            first: None,
            input: None,
            graph: None,
            out: VecDeque::with_capacity(ROOM),
            picture_frame: frame::Video::empty(),
            sound_frame: frame::Audio::empty(),
            packer: Packer::new(),
            finished: false,
            flushed: false,
            captions: VecDeque::new(),
            source_keys: VecDeque::new(),
            filtered_rate: None,
            last_put: None,
            telling: Telling::default(),
            fresh: true,
            timing: Timing::new("filter"),
            copying: Timing::new("copy"),
        }
    }

    /// The same filter, whose pictures' sides are as `sides` asks ([`fitted_to_multiples`]).
    pub(crate) fn in_multiples(mut self, sides: Sides) -> Filter {
        self.multiples = Some(sides);
        self
    }

    /// The same filter, which goes on giving pictures of the size and pixel shape of its first, whatever comes: for
    /// an encoder whose setup is said once.
    pub(crate) fn in_its_first_size(mut self) -> Filter {
        self.keeps_size = true;
        self
    }

    /// Pictures a second of the input, in thousandths, when it says.
    fn source_rate(&self) -> Option<u32> {
        self.input
            .as_ref()
            .and_then(PictureDescription::of)
            .and_then(|picture| picture.frame_rate)
    }

    /// How far the input's pictures are still to be turned clockwise when shown, when it says.
    fn input_rotation(&self) -> Option<u32> {
        self.input
            .as_ref()
            .and_then(PictureDescription::of)
            .and_then(|picture| picture.rotation)
    }

    fn graph_for_picture(
        &self,
        frame: &frame::Video,
        time_base: Rational,
    ) -> Result<filter::Graph, ffmpeg::Error> {
        let turn = turn_now(&self.holds, self.input_rotation());
        let aspect = raw::frame_pixel_aspect(frame);
        // With a size to keep, that is what sizes the picture, and no limit on it does.
        let sized = |limit: &Limit| {
            limit.property == picture_property::WIDTH || limit.property == picture_property::HEIGHT
        };
        let holds: Vec<Limit> = self
            .holds
            .iter()
            .filter(|limit| self.first.is_none() || !sized(limit))
            .cloned()
            .collect();
        let mut spec = picture_graph(
            &holds,
            frame.width(),
            frame.height(),
            self.source_rate(),
            aspect,
            turn,
            self.multiples.filter(|_| self.first.is_none()),
        );
        if let Some(first) = self.first {
            let turned = match turn {
                90 | 270 => (
                    (frame.height(), frame.width()),
                    aspect.map(|(across, down)| (down, across)),
                ),
                _ => ((frame.width(), frame.height()), aspect),
            };
            spec = format!("{spec},{}", fitted_into(first, turned.0, turned.1));
        }
        picture_graph_of(frame, time_base, &spec)
    }

    fn graph_for_sound(
        &self,
        frame: &frame::Audio,
        time_base: Rational,
    ) -> Result<filter::Graph, ffmpeg::Error> {
        let spec = sound_graph(&self.holds, frame.rate(), u32::from(frame.channels()));
        let args = format!(
            "time_base={}/{}:sample_rate={}:sample_fmt={}:channel_layout={}",
            time_base.numerator(),
            time_base.denominator().max(1),
            frame.rate(),
            frame.format().name(),
            frame_layout(frame)
        );
        graph_of("abuffer", &args, "abuffersink", &spec)
    }

    fn time_base(&self) -> Rational {
        let read = self.input.as_ref().and_then(|input| {
            if self.picture {
                PictureDescription::of(input).and_then(|picture| picture.time_base)
            } else {
                read_sound(input).and_then(|sound| sound.time_base)
            }
        });
        read.map_or(Rational(1, 1_000_000), rational_of)
    }

    fn drain(&mut self) -> Result<(), ProviderError> {
        self.drain_to(ROOM, false)
    }

    /// Takes what the graph has until `room` units wait; `retiring`, the graph was told its end to make way for a
    /// new one, and its end ends nothing.
    fn drain_to(&mut self, room: usize, retiring: bool) -> Result<(), ProviderError> {
        let Some(graph) = self.graph.as_mut() else {
            return Ok(());
        };
        while self.out.len() < room && !self.finished {
            let Some(mut sink) = graph.get("out") else {
                return Err(cibucan::error::internal("the filters have no way out"));
            };
            let got = if self.picture {
                self.timing
                    .time(|| raw::next_frame(&mut sink.sink(), &mut self.picture_frame))
            } else {
                self.timing
                    .time(|| raw::next_frame(&mut sink.sink(), &mut self.sound_frame))
            };
            match got {
                Ok(()) => {}
                Err(error) if again(&error) => return Ok(()),
                Err(ffmpeg::Error::Eof) if retiring => return Ok(()),
                Err(ffmpeg::Error::Eof) => {
                    self.finished = true;
                    return Ok(());
                }
                Err(error) => return Err(failed("filtering", error)),
            }
            let time_base = sink.sink().time_base();
            let fresh = core::mem::take(&mut self.fresh);
            if self.picture && self.keeps_size && self.first.is_none() {
                self.first = Some(Size {
                    width: self.picture_frame.width(),
                    height: self.picture_frame.height(),
                    aspect: raw::frame_pixel_aspect(&self.picture_frame),
                });
            }
            let unit = if self.picture {
                if fresh {
                    let rate = self
                        .input
                        .as_ref()
                        .and_then(PictureDescription::of)
                        .and_then(|picture| picture.frame_rate);
                    let held_rate = held_rate(&self.holds, rate);
                    // A picture turned here needs no more turning; else it still needs what it did.
                    let input_rotation = self
                        .input
                        .as_ref()
                        .and_then(PictureDescription::of)
                        .and_then(|picture| picture.rotation);
                    let rotation = if turn_now(&self.holds, input_rotation) == 0 {
                        input_rotation
                    } else {
                        Some(0)
                    };
                    let said = picture_description(
                        &self.picture_frame,
                        time_base,
                        held_rate.or(rate),
                        None,
                    );
                    self.telling.say(turned(said, rotation), false);
                }
                if let (Some(at), Some(rate)) = (self.picture_frame.pts(), self.filtered_rate) {
                    let at = at.rescale(time_base, MICROSECONDS);
                    let mut key = false;
                    while self.source_keys.front().is_some_and(|when| *when <= at) {
                        self.source_keys.pop_front();
                        key = true;
                    }
                    raw::set_key(&mut self.picture_frame, key);
                    if !self.captions.is_empty() {
                        // It stands for every picture up to half of one of its own after it.
                        let until = at + 500_000_000 / i64::from(rate);
                        carry_captions(&mut self.captions, until, &mut self.picture_frame);
                    }
                }
                raw::picture_unit(&mut self.picture_frame)
            } else {
                let frame = if Packer::needed(&self.sound_frame) {
                    self.packer.pack(&self.sound_frame, time_base)?
                } else {
                    &mut self.sound_frame
                };
                if fresh {
                    self.telling.say(sound_description(frame, time_base), false);
                }
                raw::sound_unit(frame)
            };
            let unit = unit
                .ok_or_else(|| cibucan::error::internal("a filtered frame does not fit a unit"))?;
            self.out.push_back(unit);
            self.telling.made();
        }
        Ok(())
    }

    /// Ends the graph made for the input before a change, keeping every frame it still held: the next unit
    /// builds a graph for the new input.
    fn retire(&mut self) -> Result<(), ProviderError> {
        if let Some(graph) = self.graph.as_mut()
            && let Some(mut source) = graph.get("in")
        {
            source
                .source()
                .flush()
                .map_err(|why| failed("the filters' end", why))?;
        }
        self.drain_to(usize::MAX, true)?;
        self.graph = None;
        self.fresh = true;
        Ok(())
    }

    /// Makes way for a picture shown at `at`, in microseconds, in a graph that holds a rate. That graph gives the
    /// last picture again for as long as none comes, and gives none where the clock went back: it is ended when the
    /// clock jumped, or when no picture came for a second and the rate is not one to be made whatever comes. The
    /// captions that wait have waited no longer for it.
    fn follow(&mut self, at: i64) -> Result<(), ProviderError> {
        let made = |limit: &Limit| {
            limit.property == picture_property::FRAME_RATE
                && limit.compare == cibucan::model::compare::EXACTLY
        };
        let ahead = if self.holds.iter().any(made) {
            JUMP_AHEAD_SECONDS
        } else {
            1
        };
        let jumped = |last: &i64| at - last > ahead * 1_000_000 || last - at > 1_000_000;
        let last = self.last_put.replace(at);
        if let Some(last) = last.filter(jumped) {
            self.retire()?;
            if !self.source_keys.is_empty() {
                self.source_keys.clear();
                self.source_keys.push_back(at);
            }
            for (when, _) in &mut self.captions {
                *when += at - last;
            }
        }
        Ok(())
    }
}

const MICROSECONDS: Rational = Rational(1, 1_000_000);

/// The most bytes of captions one picture carries: 31 pairs of three.
const MOST_CAPTIONS: usize = 93;

/// How long captions wait for a picture with room for them, in microseconds. A second of the fullest there are, 600
/// pairs, is carried by five pictures a second in four seconds, so a burst comes out whole; longer, and words come
/// under pictures they have nothing to do with.
const LONGEST_WAIT: i64 = 5_000_000;

/// The pairs of a picture's `captions` that say something: one that is not valid only fills the picture's share. Of
/// the newer captions the first of those is kept, which ends what came before it.
fn without_padding(captions: &[u8]) -> Vec<u8> {
    let mut ended = false;
    let pairs = captions.as_chunks::<3>().0.iter();
    let kept = pairs.filter(|pair| {
        let (valid, newer) = (pair[0] & 0x04 != 0, pair[0] & 0x02 != 0);
        let ends = !valid && newer && !ended;
        if newer {
            ended = !valid;
        }
        valid || ends
    });
    kept.flatten().copied().collect()
}

/// Puts on `picture` the captions of those of `waiting` before `until`, in microseconds, as many as it can carry.
/// Those that waited [`LONGEST_WAIT`] are dropped, all the pairs of a picture together.
fn carry_captions(waiting: &mut VecDeque<(i64, Vec<u8>)>, until: i64, picture: &mut frame::Video) {
    while let Some((when, _)) = waiting.front()
        && *when < until - LONGEST_WAIT
    {
        waiting.pop_front();
    }
    let mut due = Vec::new();
    while let Some((when, captions)) = waiting.front() {
        if *when >= until || due.len() + captions.len() > MOST_CAPTIONS {
            break;
        }
        due.extend(captions);
        waiting.pop_front();
    }
    if !due.is_empty() {
        raw::give_captions(picture, &due);
    }
}

fn graph_of(
    source: &str,
    args: &str,
    sink: &str,
    spec: &str,
) -> Result<filter::Graph, ffmpeg::Error> {
    let found = |name: &str| filter::find(name).ok_or(ffmpeg::Error::FilterNotFound);
    let mut graph = filter::Graph::new();
    graph.add(&found(source)?, "in", args)?;
    graph.add(&found(sink)?, "out", "")?;
    graph.output("in", 0)?.input("out", 0)?.parse(spec)?;
    graph.validate()?;
    Ok(graph)
}

/// The graph `spec` for pictures like `frame`.
pub(crate) fn picture_graph_of(
    frame: &frame::Video,
    time_base: Rational,
    spec: &str,
) -> Result<filter::Graph, ffmpeg::Error> {
    // The shape of a pixel goes in, so the filters keep the shown shape and say it of what they give; so does the
    // range, or they give a picture of full range as one of limited.
    let (across, down) = raw::frame_pixel_aspect(frame).unwrap_or((1, 1));
    let range = match frame.color_range() {
        _ if !raw::filters_are_told_the_range() => "",
        Range::JPEG => ":range=pc",
        Range::MPEG => ":range=tv",
        Range::Unspecified => "",
    };
    let args = format!(
        "video_size={}x{}:pix_fmt={}:time_base={}/{}:pixel_aspect={across}/{down}{range}",
        frame.width(),
        frame.height(),
        ffmpeg::ffi::AVPixelFormat::from(frame.format()) as i32,
        time_base.numerator(),
        time_base.denominator().max(1)
    );
    graph_of("buffer", &args, "buffersink", &by_fields(spec))
}

/// `spec` with every scale in it taking the two fields of a picture that says it has them each by itself.
fn by_fields(spec: &str) -> String {
    let steps = spec.split(',').map(|step| {
        if step.starts_with("scale=") {
            format!("{step}:interl=-1")
        } else {
            step.to_string()
        }
    });
    steps.collect::<Vec<_>>().join(",")
}

impl Part for Filter {
    fn described(&mut self, _input: u32, description: &Map) -> Result<(), ProviderError> {
        if let Some(now) = &self.input
            && now != description
        {
            let same = if self.picture {
                same_pictures(now, description)
            } else {
                same_sound(now, description)
            };
            if !same {
                // A new size, layout or rate: the graph made for the old gives what it holds, and one is built for
                // the new at its first unit.
                self.retire()?;
            }
            // Its output is said again at the next frame, and is a change only if it differs.
            self.fresh = true;
        }
        self.input = Some(description.clone());
        Ok(())
    }

    fn put(&mut self, _input: u32, unit: Unit) -> Result<Option<Unit>, ProviderError> {
        self.drain()?;
        if self.out.len() >= ROOM {
            return Ok(Some(unit));
        }
        let Some(input) = self.input.clone() else {
            return Err(cibucan::error::bad_value(
                "a filter was given a unit it was not told of",
            ));
        };
        let time_base = self.time_base();
        if self.picture {
            let picture = PictureDescription::of(&input)
                .ok_or_else(|| cibucan::error::bad_value("a picture filter takes pictures"))?;
            let format = pixel_of(&picture.layout).unwrap_or(format::Pixel::YUV420P);
            let (width, height) = shown(&picture);
            let mut frame = raw::picture_of(unit, format, width, height)
                .ok_or_else(|| cibucan::error::bad_value("not a picture of this flow"))?;
            if raw::on_device(&frame) {
                frame = self
                    .copying
                    .time(|| raw::download(&frame))
                    .map_err(|why| failed("a picture could not leave its device", why))?;
            }
            // What the flow states, else what the host said: the filters convert by it, never by a guess.
            Colour::of(&picture).or(&self.fallback).onto(&mut frame);
            if let Some(aspect) = picture.pixel_aspect {
                raw::set_frame_pixel_aspect(&mut frame, (aspect.width, aspect.height));
            }
            // A graph that drops pictures drops their captions with them: they are kept here for it.
            let rate = if self.graph.is_some() {
                self.filtered_rate
            } else {
                held_rate(&self.holds, picture.frame_rate)
            };
            if let Some(rate) = rate
                && let Some(at) = frame.pts()
            {
                // Lasting one picture of the rate, the graph's last is given once at its end, however short it was.
                let rate = Rational(1000, i32::try_from(rate).unwrap_or(i32::MAX));
                raw::set_frame_lasts(&mut frame, 1i64.rescale(rate, time_base).max(1));
                let at = at.rescale(time_base, MICROSECONDS);
                self.follow(at)?;
                if raw::is_key(&frame) {
                    self.source_keys.push_back(at);
                }
                if let Some(captions) = raw::take_captions(&mut frame) {
                    self.captions.push_back((at, without_padding(&captions)));
                }
            }
            if self.graph.is_none() {
                self.filtered_rate = rate;
                self.graph = Some(
                    self.graph_for_picture(&frame, time_base)
                        .map_err(|why| failed("the filters could not be made", why))?,
                );
            }
            let graph = self
                .graph
                .as_mut()
                .ok_or_else(|| cibucan::error::internal("no filters"))?;
            let mut source = graph
                .get("in")
                .ok_or_else(|| cibucan::error::internal("the filters have no way in"))?;
            self.timing
                .time(|| source.source().add(&frame))
                .map_err(|why| failed("filtering", why))?;
        } else {
            let sound = read_sound(&input)
                .ok_or_else(|| cibucan::error::bad_value("a sound filter takes sound"))?;
            let sample = sample_of(sound.format.as_deref(), sound.bytes, sound.planar);
            let frames = unit.parts().first().map_or(0, |part| part.len) as usize
                / (sound.bytes.max(1) as usize
                    * if sound.planar {
                        1
                    } else {
                        sound.channels.max(1) as usize
                    });
            let frame = raw::sound_of(
                unit,
                sample,
                (sound.channels, sound.speakers.as_deref()),
                sound.sample_rate,
                frames,
            )
            .ok_or_else(|| cibucan::error::bad_value("not sound of this flow"))?;
            if self.graph.is_none() {
                self.graph = Some(
                    self.graph_for_sound(&frame, time_base)
                        .map_err(|why| failed("the filters could not be made", why))?,
                );
            }
            let graph = self
                .graph
                .as_mut()
                .ok_or_else(|| cibucan::error::internal("no filters"))?;
            let mut source = graph
                .get("in")
                .ok_or_else(|| cibucan::error::internal("the filters have no way in"))?;
            self.timing
                .time(|| source.source().add(&frame))
                .map_err(|why| failed("filtering", why))?;
        }
        self.drain()?;
        Ok(None)
    }

    fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
        if self.flushed {
            return Ok(());
        }
        self.flushed = true;
        match self.graph.as_mut() {
            Some(graph) => {
                if let Some(mut source) = graph.get("in") {
                    source
                        .source()
                        .flush()
                        .map_err(|why| failed("the filters' end", why))?;
                }
                self.drain()
            }
            None => {
                self.finished = true;
                Ok(())
            }
        }
    }

    fn take(&mut self, _output: u32) -> Result<Option<Unit>, ProviderError> {
        if self.out.is_empty() {
            self.drain()?;
        }
        let unit = self.out.pop_front();
        if unit.is_some() {
            self.telling.taken();
        }
        Ok(unit)
    }

    fn ended(&self, _output: u32) -> bool {
        self.finished && self.out.is_empty()
    }

    fn describe(&self, _output: u32) -> Option<Map> {
        self.telling.describe()
    }

    fn changes(&self, _output: u32) -> u64 {
        self.telling.changes()
    }

    fn timings(&self) -> Vec<Timing> {
        alloc::vec![self.timing.clone(), self.copying.clone()]
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Encode: pictures or sound to packets.

/// What an encoder is asked.
#[derive(Debug, Clone, Default)]
pub(crate) struct Asked {
    /// Bits a second.
    pub bit_rate: Option<u64>,
    /// Say the codec's setup once, in the description, rather than in the stream: what MP4 and Matroska want.
    pub global_header: bool,
    /// Milliseconds between places a decoder can begin at.
    pub keyframe_ms: u32,
    /// Pictures coded from both sides at most in a row; the encoder's own choice when absent.
    pub b_frames: Option<u32>,
    /// The host's colour, for pictures that state none (a filter to RGB reads it).
    pub colour: Colour,
    /// Which pictures are coded by themselves by a rule, when one is (`Keyframes`): the encoder's own then come no
    /// oftener than every ten seconds, and with a rule on a clock none where the picture changes.
    pub keyframes: Option<Keyframes>,
    /// Whether the rate pictures come at is read from the times of the first of them before the encoder opens: an
    /// input read from its middle may state how many fields there are, or how its clock ticks.
    pub rate_from_times: bool,
    /// The speed-for-size preset of the encoders that have one (`veryfast` when not said).
    pub preset: Option<String>,
    /// Each picture coded as soon as it comes, none held back to look ahead (`zerolatency`), where the encoder says.
    pub low_latency: bool,
    /// Asked for no bit rate, an encoder that codes to a quality does (x264, x265, SVT-AV1, rav1e, libaom); the
    /// others are given one for the size and rate of their pictures, as every encoder is without this.
    pub to_quality: bool,
    /// The language of the track it codes, said of its packets.
    pub language: Option<String>,
    /// Sound that changes its rate, channels or samples goes on in the encoder it began with, brought to what that
    /// was: a broadcast goes from surround to stereo and back between a programme and what interrupts it. Else the
    /// encoder opens anew, or refuses where its setup was said once.
    pub one_sound: bool,
}

/// The layouts sound of so many channels is coded with where the encoder does not take its own, the one wanted
/// first and then what it is brought down to. Surround whose side channels are named as such is one AAC writes only
/// as a layout of its own that many decoders refuse; naming them as the usual surround costs nothing.
fn usual_layouts(channels: u16) -> Vec<ffmpeg::ChannelLayout> {
    use ffmpeg::ChannelLayout;
    let surround = [
        ChannelLayout::_5POINT1_BACK,
        ChannelLayout::_5POINT1,
        ChannelLayout::STEREO,
    ];
    match channels {
        1 => alloc::vec![ChannelLayout::MONO, ChannelLayout::STEREO],
        6 => surround.to_vec(),
        8 => [ChannelLayout::_7POINT1]
            .into_iter()
            .chain(surround)
            .collect(),
        _ => alloc::vec![ChannelLayout::STEREO, ChannelLayout::MONO],
    }
}

/// What a sound encoder takes: its samples, rate and layout as a graph of filters is told it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SoundForm {
    sample: format::Sample,
    rate: u32,
    layout: String,
    /// Samples it takes at a time; 0 for any.
    block: u32,
}

/// Whether an encoder codes to a quality of its own when no bit rate is asked.
fn has_quality(name: &str) -> bool {
    matches!(
        name,
        "libx264" | "libx265" | "libsvtav1" | "librav1e" | "libaom-av1"
    )
}

/// How long an encoder may say it has no room for a picture, while what it made is taken from it, before that is
/// the run's end.
const FULL_FOR: core::time::Duration = core::time::Duration::from_secs(5);
/// How long is waited between two tries at an encoder with no room: the libraries say when there is some no other
/// way than by taking the picture.
const FULL_TRY: core::time::Duration = core::time::Duration::from_millis(2);
/// How far back a picture's time may be, in seconds, to be one out of order: a clock's jump is further.
const LATE_SECONDS: i64 = 1;

/// Runs `tried` with the libraries saying nothing: a codec of the system's that is not there, or does not open,
/// says so loudly, and that is no error of the run's when another is tried after it.
pub(crate) fn quietly<T>(tried: impl FnOnce() -> T) -> T {
    let was = ffmpeg::log::get_level();
    ffmpeg::log::set_level(ffmpeg::log::Level::Quiet);
    let found = tried();
    if let Ok(was) = was {
        ffmpeg::log::set_level(was);
    }
    found
}

/// How many seconds an encoder may go before it codes a picture by itself unasked, where a rule says which are:
/// well past where it is told to.
const UNASKED_SECONDS: u64 = 10;

enum Encoder {
    Picture(encoder::video::Encoder),
    Sound(encoder::audio::Encoder),
}

/// The clock of an encoder that counts in pictures of its own rate, against the pictures' own.
#[derive(Debug, Clone, Copy)]
struct Counted {
    /// The encoder's time base: one picture.
    own: Rational,
    /// The pictures' time base.
    base: Rational,
    /// The time, in `base`, that `own` counts from.
    from: i64,
    /// The last picture given, in `own`.
    last: Option<i64>,
}

/// What an encoder was given and gave: in all, and since it was opened.
#[derive(Default)]
struct Counts {
    made: u64,
    put_now: u64,
    made_now: u64,
    /// The encoder's own clock, where it has one.
    clock: Option<Counted>,
    /// A stand-in for an encoder that loses packets: whether the packet of this number is given.
    #[cfg(test)]
    gives: Option<fn(u64) -> bool>,
    #[cfg(test)]
    numbered: u64,
    #[cfg(test)]
    at_end: Option<fn() -> Result<(), ProviderError>>,
}

impl Counts {
    /// Hands on the packet the encoder just gave.
    fn hand_on(
        &mut self,
        packet: &mut Packet,
        out: &mut VecDeque<Unit>,
    ) -> Result<(), ProviderError> {
        #[cfg(test)]
        {
            self.numbered += 1;
            if self.gives.is_some_and(|gives| !gives(self.numbered - 1)) {
                return Ok(());
            }
        }
        // Its packets go on with the pictures' times.
        if let Some(clock) = self.clock {
            packet.rescale_ts(clock.own, clock.base);
            packet.set_pts(packet.pts().map(|at| at + clock.from));
            packet.set_dts(packet.dts().map(|at| at + clock.from));
        }
        let unit = raw::packet_unit(packet)
            .ok_or_else(|| cibucan::error::internal("a packet does not fit a unit"))?;
        out.push_back(unit);
        self.made += 1;
        self.made_now += 1;
        Ok(())
    }
}

/// Encode with one of the libraries' encoders, by its name: the first of those it is given that opens, each but the
/// last tried quietly (the system's own before FFmpeg's).
pub(crate) struct Encode {
    #[cfg(test)]
    asks: Option<Sides>,
    name: String,
    /// The encoders tried in turn when it opens; the one that opened, once one did.
    names: Vec<String>,
    picture: bool,
    asked: Asked,
    /// The device it encodes pictures from memory on; `None` where the libraries choose.
    device: Option<Arc<raw::Device>>,
    input: Option<Map>,
    encoder: Option<Encoder>,
    /// Pictures in a format or a range the encoder does not take, or sound in blocks it does not take, go through this
    /// first.
    convert: Option<filter::Graph>,
    /// What the encoder of pictures takes, once open; and whether what it is given now comes in full range.
    picture_form: Option<PictureForm>,
    comes_full: bool,
    converted_picture: frame::Video,
    /// The converted picture waits for the encoder to have room.
    converted_waits: bool,
    converted_sound: frame::Audio,
    /// What the sound encoder takes, once open; and the time base of the sound given.
    sound_form: Option<SoundForm>,
    sound_base: Rational,
    packet: Packet,
    out: VecDeque<Unit>,
    time_base: Rational,
    eof: bool,
    finished: bool,
    description: Option<Map>,
    /// The description waits for the first packet: the setup was asked for once, up front, and the encoder did not
    /// say it when it opened (the system's encoders say it with their first output).
    setup_later: bool,
    /// The next picture is coded by itself: asked of it.
    key_next: bool,
    /// The rule that marks which pictures are coded by themselves, when one does.
    marks: Option<Marks>,
    /// The first pictures, each with whether it is to be coded by itself, kept until they say how often they come;
    /// and the rate they said, in thousandths a second.
    first: Vec<(frame::Video, bool)>,
    rate_seen: Option<u32>,
    /// The time of the last picture given, in nanoseconds.
    last_ns: Option<i64>,
    /// The bit rate the encoder is opened anew with at the next picture: held while it runs.
    bit_rate_next: Option<u64>,
    /// Units given, units made, the changes of description told and the one to tell when the units before it
    /// are given.
    taken: u64,
    counts: Counts,
    changes: u64,
    change_at: Option<u64>,
    timing: Timing,
    converting: Timing,
}

/// What an encoder of pictures was opened to take.
#[derive(Debug, Clone)]
struct PictureForm {
    /// The step that fits a picture's sides to what the encoder asks of them.
    fit: Option<String>,
    format: format::Pixel,
    full: bool,
}

fn is_full(frame: &frame::Video) -> bool {
    frame.color_range() == Range::JPEG
}

/// Whether the stream `encoder` makes says its range. MPEG-2 has no word for it, and FFmpeg tells neither Media
/// Foundation nor V4L2: what they make is read as limited.
fn says_range(encoder: &str) -> bool {
    !(encoder.starts_with("mpeg2")
        || encoder.starts_with("mpeg1")
        || encoder.ends_with("_mf")
        || encoder.ends_with("_v4l2m2m"))
}

/// The parameter sets (H.264's, or HEVC's) that begin `packet`, each after a start code: a setup the containers
/// take in that form too.
fn parameter_sets(packet: &[u8], hevc: bool) -> Vec<u8> {
    let mut sets = Vec::new();
    let starts: Vec<usize> = (0..packet.len().saturating_sub(3))
        .filter(|&i| packet[i] == 0 && packet[i + 1] == 0 && packet[i + 2] == 1)
        .collect();
    for (n, &start) in starts.iter().enumerate() {
        let body = start + 3;
        let end = starts.get(n + 1).map_or(packet.len(), |&next| {
            if next > 0 && packet[next - 1] == 0 {
                next - 1
            } else {
                next
            }
        });
        if body >= end {
            continue;
        }
        let kind = if hevc {
            (packet[body] >> 1) & 0x3F
        } else {
            packet[body] & 0x1F
        };
        let wanted = if hevc {
            (32..=34).contains(&kind)
        } else {
            kind == 7 || kind == 8
        };
        if wanted {
            sets.extend_from_slice(&[0, 0, 0, 1]);
            sets.extend_from_slice(&packet[body..end]);
        }
    }
    sets
}

impl Encode {
    fn quantizer(&self) -> Option<i32> {
        (self.name == "mpeg2video" && self.asked.to_quality && self.asked.bit_rate.is_none())
            .then_some(crate::arguments::MPEG2_QUANTIZER * ffmpeg::ffi::FF_QP2LAMBDA)
    }

    pub(crate) fn new(name: &str, picture: bool, asked: Asked) -> Encode {
        Encode::trying(&[name], picture, asked)
    }

    /// An encoder of the first of `names` that opens, the others tried before it quietly.
    pub(crate) fn trying(names: &[&str], picture: bool, asked: Asked) -> Encode {
        let marks = asked.keyframes.map(Marks::new);
        Encode {
            #[cfg(test)]
            asks: None,
            name: names.last().map(ToString::to_string).unwrap_or_default(),
            names: names.iter().map(ToString::to_string).collect(),
            picture,
            asked,
            device: None,
            input: None,
            encoder: None,
            convert: None,
            picture_form: None,
            comes_full: false,
            converted_picture: frame::Video::empty(),
            converted_waits: false,
            converted_sound: frame::Audio::empty(),
            sound_form: None,
            sound_base: Rational(1, 1),
            packet: Packet::empty(),
            out: VecDeque::with_capacity(ROOM),
            time_base: Rational(1, 1),
            eof: false,
            finished: false,
            description: None,
            setup_later: false,
            key_next: false,
            marks,
            first: Vec::new(),
            rate_seen: None,
            last_ns: None,
            bit_rate_next: None,
            taken: 0,
            counts: Counts::default(),
            changes: 0,
            change_at: None,
            timing: Timing::new("encode"),
            converting: Timing::new("copy"),
        }
    }

    /// The same, whatever its encoder's name says it asks of a picture's sides.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn asking(mut self, sides: Sides) -> Encode {
        self.asks = Some(sides);
        self
    }

    /// The same, encoding on `device`.
    #[must_use]
    pub(crate) fn on(mut self, device: Arc<raw::Device>) -> Encode {
        self.device = Some(device);
        self
    }

    /// Opens the first of its encoders that opens for pictures like `frame`; the last says why none did.
    fn open_picture(&mut self, frame: &frame::Video) -> Result<(), ProviderError> {
        let names = self.names.clone();
        let mut why = cibucan::error::unsupported("no encoder was named");
        for (at, name) in names.iter().enumerate() {
            let last = at + 1 == names.len();
            if !last && encoder::find_by_name(name).is_none() {
                continue;
            }
            self.name.clone_from(name);
            self.convert = None;
            let opened = if last {
                self.open_picture_as(frame)
            } else {
                quietly(|| self.open_picture_as(frame))
            };
            match opened {
                Ok(()) => {
                    told(&format!("the picture is encoded by `{name}`"));
                    // Opened anew later, it is this one.
                    self.names = alloc::vec![name.clone()];
                    return Ok(());
                }
                Err(error) => why = error,
            }
        }
        Err(why)
    }

    fn open_picture_as(&mut self, frame: &frame::Video) -> Result<(), ProviderError> {
        let codec = encoder::find_by_name(&self.name).ok_or_else(|| {
            cibucan::error::unsupported(&format!("no encoder `{}` here", self.name))
        })?;
        let picture = self
            .input
            .as_ref()
            .and_then(PictureDescription::of)
            .unwrap_or_default();
        let mut made = codec::Context::new_with_codec(codec)
            .encoder()
            .video()
            .map_err(|why| failed("an encoder", why))?;
        let on_device = raw::on_device(frame);
        // What the filter before could not know: which of several encoders would open, and what it asks of the sides.
        let asks = sides(&self.name);
        #[cfg(test)]
        let asks = self.asks.unwrap_or(asks);
        let fit = (!on_device && asks.of > 2)
            .then(|| {
                let size = (frame.width(), frame.height());
                fitted_to_multiples("scale", size, (None, None), asks)
            })
            .flatten();
        let (width, height) = match &fit {
            Some(_) => (
                multiple(frame.width(), asks.of),
                multiple(frame.height(), asks.of),
            ),
            None => (frame.width(), frame.height()),
        };
        made.set_width(width);
        made.set_height(height);
        let takes: Vec<format::Pixel> = codec
            .video()
            .ok()
            .and_then(|video| video.formats().map(Iterator::collect))
            .unwrap_or_default();
        // The system's encoders name planar formats they do not take from memory: NV12 is what they do. Android's
        // takes the two colours in one plane, as a device's memory has them.
        let system = self.name.ends_with("_mf") || self.name.ends_with("_mediacodec");
        if let Some(device) = self.device.as_ref().filter(|_| !on_device) {
            raw::encode_on(&mut made, device);
        }
        let format = if on_device {
            raw::encode_from_surfaces(&mut made, frame);
            frame.format()
        } else if (takes.is_empty() || takes.contains(&frame.format()))
            && !(system && frame.format() != format::Pixel::NV12)
        {
            frame.format()
        } else if system {
            format::Pixel::NV12
        } else if takes.contains(&format::Pixel::YUV420P) {
            format::Pixel::YUV420P
        } else {
            takes[0]
        };
        let range = if is_full(frame) && !says_range(&self.name) {
            Range::MPEG
        } else {
            frame.color_range()
        };
        self.picture_form = Some(PictureForm {
            fit: fit.clone(),
            format,
            full: range == Range::JPEG,
        });
        if !on_device {
            self.convert_from(frame)?;
            made.set_format(format);
        }
        let rate = self.rate_seen.or(picture.frame_rate).unwrap_or(30_000);
        let said = Rational(i32::try_from(rate).unwrap_or(30_000), 1000);
        let clock = (codec.id() == codec::Id::MPEG2VIDEO).then(|| Counted {
            own: mpeg_rate(said).invert(),
            base: self.time_base,
            from: frame.pts().unwrap_or(0),
            last: None,
        });
        made.set_time_base(clock.map_or(self.time_base, |clock| clock.own));
        made.set_frame_rate(Some(clock.map_or(said, |clock| clock.own.invert())));
        let keyframe_ms = if self.asked.keyframe_ms == 0 {
            2000
        } else {
            self.asked.keyframe_ms
        };
        // Under a rule the pictures it marks are the ones coded by themselves; the encoder's own come seldom.
        let gop_ms = match (&self.asked.keyframes, self.name.ends_with("_mediacodec")) {
            // Android's codes one by its own count, in whole seconds, and not where it is told.
            (Some(_), true) => 2000,
            (Some(_), false) => UNASKED_SECONDS * 1000,
            (None, _) => u64::from(keyframe_ms),
        };
        made.set_gop(
            u32::try_from(u64::from(rate) * gop_ms / 1_000_000)
                .unwrap_or(60)
                .max(1),
        );
        let bit_rate = self.asked.bit_rate.or_else(|| {
            (!(self.asked.to_quality && has_quality(&self.name)) && self.quantizer().is_none())
                .then(|| {
                    let kbps =
                        bitrate_for(codec.id().name(), width, height, f64::from(rate) / 1000.0);
                    u64::from(kbps) * 1000
                })
        });
        if let Some(bit_rate) = bit_rate {
            made.set_bit_rate(usize::try_from(bit_rate).unwrap_or(usize::MAX));
        }
        let mut flags = codec::flag::Flags::empty();
        if self.asked.global_header {
            flags |= codec::flag::Flags::GLOBAL_HEADER;
        }
        if let Some(lambda) = self.quantizer() {
            flags |= codec::flag::Flags::QSCALE;
            made.set_quality(lambda as usize);
        }
        // A picture marked as one to begin at needs nothing before it. It is these encoders' own default, which flags
        // set here replace.
        if matches!(self.name.as_str(), "libx264" | "libx265") {
            flags |= codec::flag::Flags::CLOSED_GOP;
        }
        // Pictures of two fields are coded as fields, as they came.
        if raw::is_interlaced(frame) {
            flags |= codec::flag::Flags::INTERLACED_DCT | codec::flag::Flags::INTERLACED_ME;
        }
        made.set_flags(flags);
        if let Some(b_frames) = self.asked.b_frames {
            made.set_max_b_frames(usize::try_from(b_frames).unwrap_or(0));
        }
        // What the pictures state is what the stream says of itself.
        raw::encode_colour(&mut made, frame, range);
        // A picture scaled to fit keeps the shape it is shown in.
        let aspect = match &fit {
            Some(fit) if !fit.starts_with("crop") => Some(shape_of(
                raw::frame_pixel_aspect(frame),
                (frame.width(), frame.height()),
                (width, height),
            )),
            _ => raw::frame_pixel_aspect(frame),
        };
        if let Some(aspect) = aspect {
            made.set_aspect_ratio(Rational(
                i32::try_from(aspect.0).unwrap_or(1),
                i32::try_from(aspect.1).unwrap_or(1),
            ));
        }
        let mut options = Dictionary::new();
        // As many threads as the encoder makes good use of, as the `ffmpeg` program asks.
        options.set("threads", "auto");
        if let Some(asked) = self.asked.bit_rate
            && self.name != "libsvtav1"
        {
            // A rate asked for is a peak, over a buffer of two seconds of it. SVT-AV1 takes a peak that is its
            // rate for a constant rate, which it makes only of pictures in order, and does not open.
            options.set("maxrate", &asked.to_string());
            options.set("bufsize", &asked.saturating_mul(2).to_string());
        }
        if self
            .asked
            .keyframes
            .is_some_and(|rule| rule != Keyframes::Counted)
        {
            // No picture coded by itself where the picture changes: another size of the same picture, made
            // elsewhere, need not see the change at the same one.
            options.set("sc_threshold", "0");
        }
        let preset = self.asked.preset.as_deref().unwrap_or("veryfast");
        match self.name.as_str() {
            "libx264" => {
                options.set("preset", preset);
                if self.asked.low_latency {
                    options.set("tune", "zerolatency");
                }
            }
            "libx265" => {
                options.set("preset", preset);
                if self.asked.low_latency {
                    options.set("tune", "zerolatency");
                }
                // A picture marked as one a decoder can begin at is made one it can begin at from nothing; and
                // it says what it did on standard error unless told not to.
                options.set("forced-idr", "1");
                options.set("x265-params", "log-level=error");
            }
            "libsvtav1" => options.set("preset", "10"),
            "libopenh264" => options.set("allow_skip_frames", "0"),
            "h264_mf" | "hevc_mf" | "av1_mf" => {
                // Peak-constrained: the rate is a ceiling. Under `cbr` (and its default) a device's encoder skips
                // pictures to keep it, giving packets of nothing.
                options.set("rate_control", "pc_vbr");
                options.set("hw_encoding", "1");
                if self.name == "h264_mf" {
                    // Windows' makes the plainest H.264 there is unless asked for the high profile, by its number.
                    options.set("profile", "100");
                }
            }
            // The system's and vendors' own: each picture as soon as it comes, none held back to look ahead, and
            // a picture marked as one to begin at made one.
            name if name.ends_with("_nvenc") => {
                options.set("preset", "p3");
                options.set("tune", "ll");
                options.set("forced-idr", "1");
            }
            name if name.ends_with("_videotoolbox") => {
                options.set("realtime", "1");
                options.set("allow_sw", "1");
            }
            // Through the NDK: a host has no Java machine to ask.
            name if name.ends_with("_mediacodec") => options.set("ndk_codec", "1"),
            _ => {}
        }
        let opened = made
            .open_with(options)
            .map_err(|why| failed(&format!("`{}` did not open", self.name), why))?;
        let parameters = codec::Parameters::from(&opened);
        let setup = raw::setup_of(&parameters);
        self.setup_later = self.asked.global_header && setup.is_empty();
        let mut packets = PacketDescription {
            codec: codec.id().name().to_string(),
            medium: medium::PICTURE.to_string(),
            time_base: time_base_of(self.time_base),
            setup: (!setup.is_empty()).then(|| Bytes::from(setup)),
            width: Some(width),
            height: Some(height),
            frame_rate: Some(rate),
            bit_rate,
            alone: raw::intra_only(codec.id()).then_some(true),
            pixel_aspect: aspect.map(|(width, height)| PixelAspect { width, height }),
            rotation: picture.rotation,
            language: self.asked.language.clone(),
            ..PacketDescription::default()
        };
        framed(&mut packets, true);
        // What the pictures state is what the stream says of itself, in the range the encoder is given them.
        let mut colour = Colour::of_frame(frame);
        colour.set_range(range);
        colour.into_packets(&mut packets);
        self.description = Some(packets.to_map());
        self.encoder = Some(Encoder::Picture(opened));
        self.counts.clock = clock;
        Ok(())
    }

    /// Makes what brings pictures like `frame` to what the encoder takes; nothing where they are that already.
    fn convert_from(&mut self, frame: &frame::Video) -> Result<(), ProviderError> {
        self.comes_full = is_full(frame);
        self.convert = None;
        let Some(form) = &self.picture_form else {
            return Ok(());
        };
        let mut steps: Vec<String> = form.fit.iter().cloned().collect();
        let changes = form.full != self.comes_full;
        if changes || (form.full && form.format != frame.format()) {
            let range = if form.full { "pc" } else { "tv" };
            steps.push(format!("scale=out_range={range}"));
        }
        if form.format != frame.format() {
            let described = form.format.descriptor();
            let name = described.map_or("yuv420p", |described| described.name());
            steps.push(format!("format={name}"));
        }
        if !steps.is_empty() {
            self.convert = Some(
                picture_graph_of(frame, self.time_base, &steps.join(","))
                    .map_err(|why| failed("a conversion for the encoder", why))?,
            );
        }
        Ok(())
    }

    fn open_sound(&mut self, frame: &frame::Audio) -> Result<(), ProviderError> {
        let codec = encoder::find_by_name(&self.name).ok_or_else(|| {
            cibucan::error::unsupported(&format!("no encoder `{}` here", self.name))
        })?;
        let mut made = codec::Context::new_with_codec(codec)
            .encoder()
            .audio()
            .map_err(|why| failed("an encoder", why))?;
        let takes = codec.audio().ok();
        let samples: Vec<format::Sample> = takes
            .as_ref()
            .and_then(|audio| audio.formats().map(Iterator::collect))
            .unwrap_or_default();
        let sample = if samples.is_empty() || samples.contains(&frame.format()) {
            frame.format()
        } else {
            samples[0]
        };
        // The sound's own rate where the encoder takes it, else 48 kHz, else the first it has.
        let rates: Vec<i32> = takes
            .as_ref()
            .and_then(|audio| audio.rates().map(Iterator::collect))
            .unwrap_or_default();
        let own = i32::try_from(frame.rate()).unwrap_or(48_000);
        let rate = match rates.as_slice() {
            [] => own,
            rates if rates.contains(&own) => own,
            rates if rates.contains(&48_000) => 48_000,
            rates => rates[0],
        };
        // Its own layout where the encoder lists it; else the usual one of as many channels.
        let listed: Vec<u64> = takes
            .as_ref()
            .and_then(|audio| audio.channel_layouts().map(Iterator::collect))
            .map(|layouts: Vec<ffmpeg::ChannelLayout>| {
                layouts.iter().map(ffmpeg::ChannelLayout::bits).collect()
            })
            .unwrap_or_default();
        let channels = frame.channels();
        let keeps = if listed.is_empty() {
            !matches!(channels, 6 | 8)
        } else {
            listed.contains(&frame.channel_layout().bits())
        };
        let usual = usual_layouts(channels)
            .into_iter()
            .find(|layout| listed.is_empty() || listed.contains(&layout.bits()))
            .filter(|_| !keeps);
        let (layout, channels) = match usual {
            Some(layout) => {
                made.set_channel_layout(layout);
                (
                    format!("0x{:x}", layout.bits()),
                    u32::try_from(layout.channels()).unwrap_or(2),
                )
            }
            None => {
                if !raw::encode_layout(&mut made, frame) {
                    return Err(cibucan::error::internal(
                        "the sound's layout could not be told",
                    ));
                }
                (frame_layout(frame), u32::from(channels))
            }
        };
        made.set_rate(rate);
        made.set_format(sample);
        made.set_time_base(Rational(1, rate));
        let bit_rate = self.asked.bit_rate.unwrap_or(160_000);
        made.set_bit_rate(usize::try_from(bit_rate).unwrap_or(160_000));
        if self.asked.global_header {
            made.set_flags(codec::flag::Flags::GLOBAL_HEADER);
        }
        let opened = made
            .open_with(Dictionary::new())
            .map_err(|why| failed(&format!("`{}` did not open", self.name), why))?;
        self.time_base = Rational(1, rate);
        let rate = u32::try_from(rate).unwrap_or(48_000);
        self.sound_form = Some(SoundForm {
            sample,
            rate,
            layout,
            block: opened.frame_size(),
        });
        self.convert_sound(frame)?;
        let parameters = codec::Parameters::from(&opened);
        let setup = raw::setup_of(&parameters);
        self.description = Some(
            PacketDescription {
                codec: codec.id().name().to_string(),
                medium: medium::SOUND.to_string(),
                time_base: time_base_of(self.time_base),
                setup: (!setup.is_empty()).then(|| Bytes::from(setup)),
                sample_rate: Some(rate),
                channels: Some(channels),
                bit_rate: Some(bit_rate),
                language: self.asked.language.clone(),
                alone: raw::intra_only(codec.id()).then_some(true),
                ..PacketDescription::default()
            }
            .to_map(),
        );
        self.encoder = Some(Encoder::Sound(opened));
        Ok(())
    }

    /// Makes the filters that bring sound like `frame` to what the encoder takes.
    fn convert_sound(&mut self, frame: &frame::Audio) -> Result<(), ProviderError> {
        let form = self
            .sound_form
            .as_ref()
            .ok_or_else(|| cibucan::error::internal("no sound encoder"))?;
        // The filters count in samples.
        let args = format!(
            "time_base=1/{rate}:sample_rate={rate}:sample_fmt={}:channel_layout={}",
            frame.format().name(),
            frame_layout(frame),
            rate = frame.rate(),
        );
        let spec = format!(
            "aformat=sample_fmts={}:sample_rates={}:channel_layouts={}",
            form.sample.name(),
            form.rate,
            form.layout
        );
        let mut graph = graph_of("abuffer", &args, "abuffersink", &spec)
            .map_err(|why| failed("a conversion for the encoder", why))?;
        if form.block > 0
            && let Some(mut sink) = graph.get("out")
        {
            sink.sink().set_frame_size(form.block);
        }
        self.convert = Some(graph);
        Ok(())
    }

    /// Opens the encoder on the pictures kept, at the rate their times say, and gives it them.
    fn begin_kept(&mut self) -> Result<(), ProviderError> {
        if self.first.is_empty() {
            return Ok(());
        }
        let first = core::mem::take(&mut self.first);
        let times: Vec<i64> = first
            .iter()
            .filter_map(|(frame, _)| frame.pts())
            .map(|at| at.rescale(self.time_base, NANOSECONDS))
            .collect();
        let stated = self
            .input
            .as_ref()
            .and_then(PictureDescription::of)
            .and_then(|picture| picture.frame_rate)
            .map_or(Rational(0, 1), |milli| {
                Rational(i32::try_from(milli).unwrap_or(i32::MAX), 1000)
            });
        let rate = rate_of(stated, &times);
        self.rate_seen = u32::try_from(
            i64::from(rate.numerator()) * 1000 / i64::from(rate.denominator().max(1)),
        )
        .ok()
        .filter(|milli| *milli > 0);
        if self.encoder.is_none() {
            self.open_picture(&first[0].0)?;
        }
        let next = core::mem::take(&mut self.key_next);
        for (mut frame, key) in first {
            self.key_next |= key;
            if self.on_its_clock(&mut frame) {
                self.give_picture(&frame)?;
            }
        }
        self.key_next |= next;
        Ok(())
    }

    /// Ends the encoder open now, keeping what it still held, and opens it anew on `frame` at the bit rate held:
    /// the change of description is told after the last unit of the old one.
    fn reopen(&mut self, frame: &frame::Video, bit_rate: u64) -> Result<(), ProviderError> {
        self.finish_encoder()?;
        self.asked.bit_rate = Some(bit_rate);
        self.open_picture(frame)
    }

    /// Ends the encoder of pictures open now, keeping every packet it still held: it is opened anew at the next
    /// picture, which begins anew, and the description it then says is told after the last packet of this one.
    fn finish_encoder(&mut self) -> Result<(), ProviderError> {
        if let Some(Encoder::Sound(_)) = self.encoder {
            // What the conversion holds goes to the encoder first.
            self.send_sound(None)?;
        } else if let Some(graph) = self.convert.as_mut() {
            if let Some(mut source) = graph.get("in") {
                let _ = source.source().flush();
            }
            if let (Some(mut sink), Some(Encoder::Picture(encoder))) =
                (graph.get("out"), self.encoder.as_mut())
            {
                while raw::next_frame(&mut sink.sink(), &mut self.converted_picture).is_ok() {
                    encoder
                        .send_frame(&self.converted_picture)
                        .map_err(|why| failed("encoding", why))?;
                }
            }
        }
        if let Some(encoder) = self.encoder.as_mut() {
            let encoder: &mut encoder::Encoder = match encoder {
                Encoder::Picture(encoder) => encoder,
                Encoder::Sound(encoder) => encoder,
            };
            encoder
                .send_eof()
                .map_err(|why| failed("the encoder's end", why))?;
            loop {
                match encoder.receive_packet(&mut self.packet) {
                    Ok(()) if nothing_in(&self.packet) => {}
                    Ok(()) => self.counts.hand_on(&mut self.packet, &mut self.out)?,
                    Err(ffmpeg::Error::Eof) => break,
                    Err(error) if again(&error) => break,
                    Err(error) => return Err(failed("encoding", error)),
                }
            }
            self.check_gave()?;
        }
        self.encoder = None;
        self.convert = None;
        if let Some(at) = self.change_at.take() {
            // A change not yet told is told now: the one after it replaces it.
            self.changes += u64::from(self.taken >= at);
        }
        self.change_at = Some(self.counts.made);
        Ok(())
    }

    /// Times `frame` on the encoder's own clock, where it has one, and answers whether it has a time there after the
    /// last picture's: an encoder takes pictures in order, each after the last.
    fn on_its_clock(&mut self, frame: &mut frame::Video) -> bool {
        let (Some(clock), Some(came)) = (self.counts.clock.as_mut(), frame.pts()) else {
            return true;
        };
        let at = (came - clock.from).rescale(clock.base, clock.own);
        if clock.last.is_some_and(|last| at <= last) {
            return false;
        }
        clock.last = Some(at);
        frame.set_pts(Some(at));
        true
    }

    /// Gives the encoder a picture. One of a device's or the system's may have no room until what it made is taken
    /// from it, and for a while after: that is done, for as long as a picture may wait.
    fn give_picture(&mut self, frame: &frame::Video) -> Result<(), ProviderError> {
        let until = Instant::now() + FULL_FOR;
        while !self.send_picture(frame)? {
            self.drain_to(usize::MAX)?;
            if Instant::now() >= until {
                return Err(cibucan::error::internal(&format!(
                    "the encoder `{}` had no room for a picture for {} s",
                    self.name,
                    FULL_FOR.as_secs()
                )));
            }
            std::thread::sleep(FULL_TRY);
        }
        Ok(())
    }

    /// Sends `frame` to the encoder, converted first when it must be. Answers whether it was taken.
    fn send_picture(&mut self, frame: &frame::Video) -> Result<bool, ProviderError> {
        let key = core::mem::take(&mut self.key_next);
        let kind = if key {
            ffmpeg::picture::Type::I
        } else {
            ffmpeg::picture::Type::None
        };
        let Some(Encoder::Picture(encoder)) = self.encoder.as_mut() else {
            return Err(cibucan::error::internal("no encoder"));
        };
        if let Some(graph) = self.convert.as_mut() {
            // A picture is converted once: one the encoder had no room for is given it again as it is.
            if !core::mem::take(&mut self.converted_waits) {
                let mut source = graph
                    .get("in")
                    .ok_or_else(|| cibucan::error::internal("no way in"))?;
                self.converting
                    .time(|| source.source().add(frame))
                    .map_err(|why| failed("converting", why))?;
                let mut sink = graph
                    .get("out")
                    .ok_or_else(|| cibucan::error::internal("no way out"))?;
                self.converting
                    .time(|| raw::next_frame(&mut sink.sink(), &mut self.converted_picture))
                    .map_err(|why| failed("converting", why))?;
            }
            self.converted_picture.set_kind(kind);
            return match self
                .timing
                .time(|| encoder.send_frame(&self.converted_picture))
            {
                Ok(()) => Ok(true),
                Err(error) if again(&error) => {
                    self.key_next |= key;
                    self.converted_waits = true;
                    Ok(false)
                }
                Err(error) => Err(failed("encoding", error)),
            };
        }
        let sent = if key {
            let mut forced = frame.clone();
            forced.set_kind(kind);
            self.timing.time(|| encoder.send_frame(&forced))
        } else {
            self.timing.time(|| encoder.send_frame(frame))
        };
        match sent {
            Ok(()) => Ok(true),
            Err(error) if again(&error) => {
                self.key_next |= key;
                Ok(false)
            }
            Err(error) => Err(failed("encoding", error)),
        }
    }

    fn send_sound(&mut self, frame: Option<&frame::Audio>) -> Result<(), ProviderError> {
        let Some(Encoder::Sound(encoder)) = self.encoder.as_mut() else {
            return Err(cibucan::error::internal("no encoder"));
        };
        let graph = self
            .convert
            .as_mut()
            .ok_or_else(|| cibucan::error::internal("no conversion"))?;
        let mut source = graph
            .get("in")
            .ok_or_else(|| cibucan::error::internal("no way in"))?;
        match frame {
            Some(frame) => source.source().add(frame),
            None => source.source().flush(),
        }
        .map_err(|why| failed("converting", why))?;
        let mut sink = graph
            .get("out")
            .ok_or_else(|| cibucan::error::internal("no way out"))?;
        let counted = sink.sink().time_base();
        while raw::next_frame(&mut sink.sink(), &mut self.converted_sound).is_ok() {
            let at = self.converted_sound.pts();
            self.converted_sound
                .set_pts(at.map(|at| at.rescale(counted, self.time_base)));
            self.timing
                .time(|| encoder.send_frame(&self.converted_sound))
                .map_err(|why| failed("encoding", why))?;
            loop {
                match encoder.receive_packet(&mut self.packet) {
                    Ok(()) if nothing_in(&self.packet) => {}
                    Ok(()) => self.counts.hand_on(&mut self.packet, &mut self.out)?,
                    Err(ffmpeg::Error::Eof) => break,
                    Err(error) if again(&error) => break,
                    Err(error) => return Err(failed("encoding", error)),
                }
            }
        }
        Ok(())
    }

    fn drain(&mut self) -> Result<(), ProviderError> {
        self.drain_to(ROOM * 4)
    }

    /// Takes what the encoder made until `room` units wait.
    fn drain_to(&mut self, room: usize) -> Result<(), ProviderError> {
        while self.out.len() < room && !self.finished {
            let received = match self.encoder.as_mut() {
                Some(Encoder::Picture(encoder)) => self
                    .timing
                    .time(|| encoder.receive_packet(&mut self.packet)),
                Some(Encoder::Sound(encoder)) => self
                    .timing
                    .time(|| encoder.receive_packet(&mut self.packet)),
                None => return Ok(()),
            };
            match received {
                Ok(()) => {}
                Err(error) if again(&error) => return Ok(()),
                Err(ffmpeg::Error::Eof) => {
                    self.finished = true;
                    return self.check_gave();
                }
                Err(error) => return Err(failed("encoding", error)),
            }
            if nothing_in(&self.packet) {
                continue;
            }
            if self.setup_later {
                self.setup_from_first_packet();
            }
            self.counts.hand_on(&mut self.packet, &mut self.out)?;
        }
        Ok(())
    }

    /// At the end of an encoder: one that took units and gave no packet, or pictures and far fewer packets, failed
    /// whatever it answered.
    fn check_gave(&mut self) -> Result<(), ProviderError> {
        let Counts {
            put_now, made_now, ..
        } = self.counts;
        self.counts.put_now = 0;
        self.counts.made_now = 0;
        let what = if self.picture {
            "pictures"
        } else {
            "units of sound"
        };
        if put_now > 0 && made_now == 0 {
            return Err(cibucan::error::internal(&format!(
                "the encoder `{}` took {put_now} {what} and gave no packet by its end",
                self.name
            )));
        }
        if self.picture && made_now * 2 < put_now {
            return Err(cibucan::error::internal(&format!(
                "the encoder `{}` took {put_now} pictures and gave {made_now} packets",
                self.name
            )));
        }
        Ok(())
    }

    /// Completes the description with the setup the encoder says now, else the one its first packet begins with.
    fn setup_from_first_packet(&mut self) {
        self.setup_later = false;
        let Some(Encoder::Picture(encoder)) = self.encoder.as_ref() else {
            return;
        };
        let mut setup = raw::setup_of(&codec::Parameters::from(encoder));
        let Some(mut described) = self.description.as_ref().and_then(PacketDescription::of) else {
            return;
        };
        if setup.is_empty() {
            let hevc = described.codec == "hevc";
            setup = parameter_sets(self.packet.data().unwrap_or(&[]), hevc);
        }
        if !setup.is_empty() {
            described.setup = Some(Bytes::from(setup));
            framed(&mut described, true);
            self.description = Some(described.to_map());
        }
    }
}

impl Part for Encode {
    fn state(&self) -> String {
        format!(
            "out {} eof {} finished {} open {} made {} later {}",
            self.out.len(),
            self.eof,
            self.finished,
            self.encoder.is_some(),
            self.counts.made,
            self.setup_later
        )
    }

    fn described(&mut self, _input: u32, description: &Map) -> Result<(), ProviderError> {
        if self.encoder.is_some()
            && let Some(now) = &self.input
        {
            let same = if self.picture {
                same_pictures(now, description)
            } else {
                same_sound(now, description)
            };
            if !same && !self.picture && self.asked.one_sound {
                // The encoder goes on: new filters bring the new sound to what it takes.
                self.convert = None;
            } else if !same {
                self.begin_kept()?;
                if self.asked.global_header {
                    // The setup was said once, up front, for a container: a new one would need a new container.
                    return Err(cibucan::error::unsupported(
                        "an encoder whose setup was said once takes no other size or rate",
                    ));
                }
                // The setup is in the stream: the encoder gives what it holds and opens anew at the next unit,
                // which begins anew, its description told after the last packet of the old.
                self.finish_encoder()?;
            }
        }
        let time_base = if self.picture {
            PictureDescription::of(description).and_then(|picture| picture.time_base)
        } else {
            read_sound(description).and_then(|sound| sound.time_base)
        };
        let time_base = time_base.map_or(Rational(1, 90_000), rational_of);
        if self.picture {
            self.time_base = time_base;
        } else {
            self.sound_base = time_base;
        }
        self.input = Some(description.clone());
        Ok(())
    }

    fn put(&mut self, _input: u32, unit: Unit) -> Result<Option<Unit>, ProviderError> {
        self.drain()?;
        if self.out.len() >= ROOM * 4 {
            return Ok(Some(unit));
        }
        let Some(input) = self.input.clone() else {
            return Err(cibucan::error::bad_value(
                "an encoder was given a unit it was not told of",
            ));
        };
        if self.picture {
            let picture = PictureDescription::of(&input)
                .ok_or_else(|| cibucan::error::bad_value("a picture encoder takes pictures"))?;
            let format = pixel_of(&picture.layout).unwrap_or(format::Pixel::YUV420P);
            let (width, height) = shown(&picture);
            let mut frame = raw::picture_of(unit, format, width, height)
                .ok_or_else(|| cibucan::error::bad_value("not a picture of this flow"))?;
            // An encoder takes pictures in order, each after the last: one a little late has nowhere to go.
            if let Some(at) = frame.pts() {
                let now = at.rescale(self.time_base, NANOSECONDS);
                if self
                    .last_ns
                    .is_some_and(|last| now <= last && last - now <= LATE_SECONDS * 1_000_000_000)
                {
                    let follows = self.marks.as_ref().is_some_and(Marks::follows_the_source);
                    self.key_next |= follows && raw::is_key(&frame);
                    return Ok(None);
                }
                if self.last_ns.is_some_and(|last| now < last) {
                    // The clock went back, and an encoder's pictures go forward: a new one begins there.
                    self.begin_kept()?;
                    if self.encoder.is_some() {
                        self.finish_encoder()?;
                    }
                }
                self.last_ns = Some(now);
            }
            // A rule marks which pictures are coded by themselves, by their time and whether the source's was.
            if let Some(marks) = self.marks.as_mut()
                && let Some(at) = frame.pts()
                && marks.marks(at.rescale(self.time_base, NANOSECONDS), raw::is_key(&frame))
            {
                self.key_next = true;
            }
            // What the decoder said of a picture is not what an encoder is to make of it.
            frame.set_kind(ffmpeg::picture::Type::None);
            if let Some(lambda) = self.quantizer() {
                raw::set_quantizer(&mut frame, lambda);
            }
            Colour::of(&picture).onto(&mut frame);
            if is_full(&frame)
                && raw::on_device(&frame)
                && !self.names.iter().all(|name| says_range(name))
            {
                // Only in memory is it brought to the range such an encoder's stream has.
                frame = self
                    .converting
                    .time(|| raw::download(&frame))
                    .map_err(|why| failed("a picture could not leave its device", why))?;
            }
            if let Some(aspect) = picture.pixel_aspect {
                raw::set_frame_pixel_aspect(&mut frame, (aspect.width, aspect.height));
            }
            if self.encoder.is_none() && self.asked.rate_from_times && self.rate_seen.is_none() {
                // Kept until there are enough to say how often they come.
                let key = core::mem::take(&mut self.key_next);
                self.first.push((frame, key));
                self.counts.put_now += 1;
                if self.first.len() >= TOLD_BY {
                    self.begin_kept()?;
                }
                self.drain()?;
                return Ok(None);
            }
            if let Some(bit_rate) = self.bit_rate_next.take()
                && self.encoder.is_some()
            {
                self.reopen(&frame, bit_rate)?;
            }
            if self.encoder.is_none() {
                self.open_picture(&frame)?;
            } else if self.comes_full != is_full(&frame) && !raw::on_device(&frame) {
                // The stream said its range when it began: the pictures are brought to it.
                self.convert_from(&frame)?;
            }
            if !self.on_its_clock(&mut frame) {
                return Ok(None);
            }
            self.give_picture(&frame)?;
        } else {
            let sound = read_sound(&input)
                .ok_or_else(|| cibucan::error::bad_value("a sound encoder takes sound"))?;
            let sample = sample_of(sound.format.as_deref(), sound.bytes, sound.planar);
            let frames = unit.parts().first().map_or(0, |part| part.len) as usize
                / (sound.bytes.max(1) as usize
                    * if sound.planar {
                        1
                    } else {
                        sound.channels.max(1) as usize
                    });
            let mut frame = raw::sound_of(
                unit,
                sample,
                (sound.channels, sound.speakers.as_deref()),
                sound.sample_rate,
                frames,
            )
            .ok_or_else(|| cibucan::error::bad_value("not sound of this flow"))?;
            let counted = Rational(1, i32::try_from(frame.rate()).unwrap_or(48_000).max(1));
            let at = frame.pts();
            frame.set_pts(at.map(|at| at.rescale(self.sound_base, counted)));
            if self.encoder.is_none() {
                self.open_sound(&frame)?;
            } else if self.convert.is_none() {
                self.convert_sound(&frame)?;
            }
            self.send_sound(Some(&frame))?;
        }
        self.counts.put_now += 1;
        self.drain()?;
        Ok(None)
    }

    fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
        if self.eof {
            return Ok(());
        }
        self.eof = true;
        #[cfg(test)]
        if let Some(first) = self.counts.at_end {
            first()?;
        }
        // Fewer pictures than the rate is told by: at what they said.
        self.begin_kept()?;
        if self.encoder.is_none() {
            self.finished = true;
            return Ok(());
        }
        if !self.picture {
            self.send_sound(None)?;
        } else if let Some(graph) = self.convert.as_mut() {
            if let Some(mut source) = graph.get("in") {
                let _ = source.source().flush();
            }
            if let (Some(mut sink), Some(Encoder::Picture(encoder))) =
                (graph.get("out"), self.encoder.as_mut())
            {
                while raw::next_frame(&mut sink.sink(), &mut self.converted_picture).is_ok() {
                    encoder
                        .send_frame(&self.converted_picture)
                        .map_err(|why| failed("encoding", why))?;
                }
            }
        }
        match self.encoder.as_mut() {
            Some(Encoder::Picture(encoder)) => encoder.send_eof(),
            Some(Encoder::Sound(encoder)) => encoder.send_eof(),
            None => Ok(()),
        }
        .map_err(|why| failed("the encoder's end", why))?;
        self.drain()
    }

    fn take(&mut self, _output: u32) -> Result<Option<Unit>, ProviderError> {
        if self.out.is_empty() {
            self.drain()?;
        }
        let unit = self.out.pop_front();
        if unit.is_some() {
            self.taken += 1;
        }
        Ok(unit)
    }

    fn ended(&self, _output: u32) -> bool {
        self.finished && self.out.is_empty()
    }

    fn describe(&self, _output: u32) -> Option<Map> {
        if self.setup_later {
            return None;
        }
        self.description.clone()
    }

    fn changes(&self, _output: u32) -> u64 {
        self.changes + u64::from(self.change_at.is_some_and(|at| self.taken >= at))
    }

    fn hold(&mut self, _output: u32, limit: &Limit) -> Result<(), ProviderError> {
        use cibucan::model::compare;
        if limit.property != property::BIT_RATE
            || !(limit.compare == compare::AT_MOST || limit.compare == compare::EXACTLY)
        {
            return Err(cibucan::error::unsupported(
                "an encoder changes its bit rate alone while it runs",
            ));
        }
        if !self.picture || self.asked.global_header {
            // Sound, or a setup said once up front for a container: a new encoder would need a new container.
            return Err(cibucan::error::unsupported(
                "this encoder's bit rate cannot change while it runs",
            ));
        }
        let rate = number(limit)
            .filter(|rate| *rate > 0)
            .ok_or_else(|| cibucan::error::bad_value("a bit rate is a number above 0"))?;
        self.bit_rate_next = Some(rate);
        Ok(())
    }

    fn ask(&mut self, _output: u32, name: &str, _value: &Value) -> Result<(), ProviderError> {
        if !self.picture {
            return Err(cibucan::error::unsupported(
                "a sound encoder knows no request: it gives what it holds at its end",
            ));
        }
        match name {
            request::KEY_FRAME => {
                self.key_next = true;
                Ok(())
            }
            cibucan::model::request::GIVE_HELD if self.eof => Ok(()),
            cibucan::model::request::GIVE_HELD => {
                self.begin_kept()?;
                if self.encoder.is_none() {
                    return Ok(());
                }
                self.finish_encoder()
            }
            _ => Err(cibucan::error::unsupported(
                "a request this encoder does not know",
            )),
        }
    }

    fn gives_held(&self) -> bool {
        self.picture
    }

    fn giving(&self) -> bool {
        !self.out.is_empty()
    }

    fn timings(&self) -> Vec<Timing> {
        alloc::vec![self.timing.clone(), self.converting.clone()]
    }

    #[cfg(test)]
    fn stand_in(&mut self, gives: fn(u64) -> bool) {
        self.counts.gives = Some(gives);
        // Named to ask for the stand-in: no encoder's own.
        self.asked.preset = None;
    }

    #[cfg(test)]
    fn stand_in_at_end(&mut self, first: fn() -> Result<(), ProviderError>) {
        self.counts.at_end = Some(first);
        self.asked.preset = None;
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Blank: a picture made for sound that has none.

/// How far the sound's clock may go before the pictures begin again where it is, in seconds.
const BLANK_GAP: i64 = 10;

/// Black pictures for as long as there is sound: one input, a track of sound's packets; its first output pictures
/// in the sound's time, its second the sound as it came.
pub(crate) struct Blank {
    base: Rational,
    sound: Option<Map>,
    /// The one picture every unit shows.
    picture: Option<Unit>,
    packets: VecDeque<Unit>,
    /// Where the next picture is, and how far the sound has come, in ticks of [`BLANK_BASE`].
    next: Option<i64>,
    up_to: i64,
    eof: bool,
}

/// The clock black pictures are placed on.
const BLANK_BASE: Rational = Rational(1, 90_000);

impl Blank {
    pub(crate) fn new() -> Blank {
        Blank {
            base: BLANK_BASE,
            sound: None,
            picture: None,
            packets: VecDeque::with_capacity(ROOM),
            next: None,
            up_to: 0,
            eof: false,
        }
    }

    /// Ticks from one picture to the next.
    fn apart() -> i64 {
        i64::from(BLANK_BASE.denominator()) / i64::from(BLANK.2)
    }

    /// Whether a picture is due where the sound has come to.
    fn due(&self) -> bool {
        self.next.is_some_and(|next| next <= self.up_to)
    }
}

/// A black picture, in three planes.
fn black() -> Option<Unit> {
    let mut picture = frame::Video::new(format::Pixel::YUV420P, BLANK.0, BLANK.1);
    for (plane, value) in [(0, 16), (1, 128), (2, 128)] {
        picture.data_mut(plane).fill(value);
    }
    raw::picture_unit(&mut picture)
}

impl Part for Blank {
    fn described(&mut self, _input: u32, description: &Map) -> Result<(), ProviderError> {
        let packets = PacketDescription::of(description)
            .ok_or_else(|| cibucan::error::bad_value("black pictures are made for packets"))?;
        self.base = rational_of(packets.time_base);
        self.sound = Some(description.clone());
        self.picture = black();
        Ok(())
    }

    fn put(&mut self, _input: u32, unit: Unit) -> Result<Option<Unit>, ProviderError> {
        // The pictures are made as they are taken: sound far ahead of them waits.
        if self.packets.len() >= ROOM * 4 || self.due() {
            return Ok(Some(unit));
        }
        let at = unit.start().rescale(self.base, BLANK_BASE);
        let gap = BLANK_GAP * i64::from(BLANK_BASE.denominator());
        if self
            .next
            .is_none_or(|next| at - next > gap || next - at > gap)
        {
            self.next = Some(at);
        }
        self.up_to = at;
        self.packets.push_back(unit);
        Ok(None)
    }

    fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
        self.eof = true;
        Ok(())
    }

    fn outputs(&self) -> u32 {
        2
    }

    fn take(&mut self, output: u32) -> Result<Option<Unit>, ProviderError> {
        if output == 1 {
            return Ok(self.packets.pop_front());
        }
        let (true, Some(at)) = (self.due(), self.next) else {
            return Ok(None);
        };
        self.next = Some(at + Blank::apart());
        let mut made = self
            .picture
            .as_mut()
            .and_then(Unit::share)
            .ok_or_else(|| cibucan::error::internal("a black picture could not be made"))?;
        made.set_place(at, Blank::apart().unsigned_abs());
        made.set_order(at);
        Ok(Some(made))
    }

    fn ended(&self, output: u32) -> bool {
        self.eof
            && if output == 1 {
                self.packets.is_empty()
            } else {
                !self.due()
            }
    }

    fn describe(&self, output: u32) -> Option<Map> {
        let sound = self.sound.as_ref()?;
        if output == 1 {
            return Some(sound.clone());
        }
        let picture = PictureDescription {
            width: BLANK.0,
            height: BLANK.1,
            layout: layout::YUV420P.to_string(),
            frame_rate: Some(BLANK.2 * 1000),
            interlaced: Some(false),
            time_base: Some(time_base_of(BLANK_BASE)),
            ..PictureDescription::default()
        };
        Some(picture.to_map())
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Join: tracks' packets into a container's bytes.

/// The bytes of one unit a join writes.
const CHUNK: usize = 256 * 1024;
/// Chunks a join holds before it stops taking packets.
const CHUNKS: usize = 16;
/// The same where what is written is given at once: little is held, so that one nobody reads soon stops taking.
const PROMPT_CHUNK: usize = 32 * 1024;
const PROMPT_CHUNKS: usize = 4;
/// Bytes of packets a join holds before it begins: what one track far ahead of another may bring.
const WAITING_BYTES: u64 = 64 << 20;

struct Chunks {
    ready: VecDeque<Unit>,
    filling: Option<Unit>,
    pool: Pool,
    /// The bytes of one unit.
    size: usize,
}

struct ChunkWriter(Arc<Mutex<Chunks>>, Wake);

impl std::io::Write for ChunkWriter {
    fn write(&mut self, mut bytes: &[u8]) -> std::io::Result<usize> {
        let whole = bytes.len();
        let mut chunks = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let size = chunks.size;
        while !bytes.is_empty() {
            if chunks.filling.is_none() {
                let unit = chunks
                    .pool
                    .take()
                    .unwrap_or_else(|| unit_of_vec(alloc::vec![0; size]));
                let mut unit = unit;
                unit.set_len(0, 0);
                chunks.filling = Some(unit);
            }
            let Some(unit) = chunks.filling.as_mut() else {
                break;
            };
            let used = unit.bytes(0).map_or(0, <[u8]>::len);
            let room = unit.bytes_mut(0).map_or(0, |bytes| bytes.len()) - used;
            let count = room.min(bytes.len());
            if let Some(into) = unit.bytes_mut(0) {
                into[used..used + count].copy_from_slice(&bytes[..count]);
            }
            unit.set_len(0, (used + count) as u64);
            bytes = &bytes[count..];
            if used + count == size
                && let Some(full) = chunks.filling.take()
            {
                chunks.ready.push_back(full);
            }
        }
        drop(chunks);
        (self.1)();
        Ok(whole)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let mut chunks = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(unit) = chunks.filling.take()
            && unit.bytes(0).is_some_and(|bytes| !bytes.is_empty())
        {
            chunks.ready.push_back(unit);
        }
        drop(chunks);
        (self.1)();
        Ok(())
    }
}

/// How a join writes its container.
#[derive(Debug, Clone, Default)]
pub(crate) struct Writing {
    /// The times are those of a clock the container need not begin at the start of, and are written as they are.
    pub keeps_clock: bool,
    /// The longest a fragment of an MP4 is, in milliseconds, where one is to end more often than at each key frame.
    pub fragment_ms: Option<u32>,
    /// Some track is handed on as it was read.
    pub handed_on: bool,
    /// How many packets may wait for a track to be described, once they have waited this long: then it is left
    /// out. Else what may wait is bounded by its bytes alone ([`WAITING_BYTES`]).
    pub patience: Option<(usize, core::time::Duration)>,
    /// What was written is given as soon as it is asked for, not once it fills a unit: somebody watches it.
    pub prompt: bool,
}

/// What the muxer of `container` is told beyond what it is. An MP4 is fragmented, since a plain one needs to seek
/// back to its start: cut at the key frames of a `picture`, or with none by time.
fn muxer_options(
    container: &str,
    writing: &Writing,
    picture: bool,
    told_by_frames: bool,
) -> Vec<(&'static str, String)> {
    let mut options = Vec::new();
    if container != "mp4" {
        return options;
    }
    // What the tracks are is written first: at once when encoders said it, and after the first fragment's frames
    // when a track is described by its first frame alone (AC-3), as one handed on may be.
    let described = if writing.handed_on || told_by_frames {
        "delay_moov"
    } else {
        "empty_moov"
    };
    let begun = if writing.keeps_clock {
        "+frag_discont"
    } else {
        ""
    };
    options.push((
        "movflags",
        format!("frag_keyframe+{described}+default_base_moof{begun}"),
    ));
    if writing.keeps_clock {
        options.push(("avoid_negative_ts", "disabled".to_string()));
    }
    let by_time = match (writing.fragment_ms, picture) {
        (Some(ms), true) => Some(u64::from(ms) * 1000),
        (Some(ms), false) => Some(u64::from(ms.min(1000)) * 1000),
        (None, true) => None,
        (None, false) => Some(1_000_000),
    };
    if let Some(microseconds) = by_time {
        options.push(("frag_duration", microseconds.to_string()));
    }
    options
}

/// What a join wrote of one of its tracks.
#[derive(Debug, Clone, Copy, Default)]
struct Track {
    /// The last decoding time written, in the container's ticks.
    last: Option<i64>,
    /// Whether a packet with a time came, and whether one without did.
    timed: bool,
    untimed: bool,
}

/// Join: packets of one or several tracks into one container's bytes.
pub(crate) struct Join {
    writing: Writing,
    /// Units it holds before it stops taking packets.
    chunks_room: usize,
    tracks: Vec<Track>,
    /// When the first packet waited.
    waited_since: Option<std::time::Instant>,
    container: String,
    essence: String,
    inputs: Vec<Option<PacketDescription>>,
    input_bases: Vec<Rational>,
    stream_bases: Vec<Rational>,
    ended: Vec<bool>,
    output: Option<raw::IoOutput>,
    begun: bool,
    waiting: VecDeque<(u32, Unit)>,
    /// The bytes of the packets waiting.
    waiting_bytes: u64,
    chunks: Arc<Mutex<Chunks>>,
    wake: Wake,
    finished: bool,
    timing: Timing,
}

impl Join {
    /// A join into the container of type `essence`, of `inputs` tracks.
    pub(crate) fn new(essence: &str, inputs: u32, wake: Wake) -> Result<Join, ProviderError> {
        Join::with(essence, inputs, wake, Writing::default())
    }

    /// A join that writes as `writing` says.
    pub(crate) fn with(
        essence: &str,
        inputs: u32,
        wake: Wake,
        writing: Writing,
    ) -> Result<Join, ProviderError> {
        let container = CONTAINERS
            .iter()
            .find(|(named, _)| *named == essence)
            .map(|(_, container)| (*container).to_string())
            .ok_or_else(|| {
                cibucan::error::unsupported(&format!("no container `{essence}` here"))
            })?;
        let (size, room) = if writing.prompt {
            (PROMPT_CHUNK, PROMPT_CHUNKS)
        } else {
            (CHUNK, CHUNKS)
        };
        Ok(Join {
            writing,
            chunks_room: room,
            tracks: alloc::vec![Track::default(); inputs as usize],
            waited_since: None,
            container,
            essence: essence.to_string(),
            inputs: alloc::vec![None; inputs as usize],
            input_bases: alloc::vec![Rational(1, 90_000); inputs as usize],
            stream_bases: alloc::vec![Rational(1, 90_000); inputs as usize],
            ended: alloc::vec![false; inputs as usize],
            output: None,
            begun: false,
            waiting: VecDeque::new(),
            waiting_bytes: 0,
            chunks: Arc::new(Mutex::new(Chunks {
                ready: VecDeque::with_capacity(room * 2),
                filling: None,
                pool: Pool::new(room + 4, size),
                size,
            })),
            wake,
            finished: false,
            timing: Timing::new("join"),
        })
    }

    fn begin(&mut self) -> Result<(), ProviderError> {
        let writer = ChunkWriter(Arc::clone(&self.chunks), Arc::clone(&self.wake));
        let mut output = raw::output_to(Box::new(writer), &self.container)
            .map_err(|why| failed("the container could not be made", why))?;
        for (at, described) in self.inputs.iter().enumerate() {
            let Some(described) = described else {
                continue;
            };
            let id = id_of(&described.codec).ok_or_else(|| {
                cibucan::error::unsupported(&format!("no codec `{}` here", described.codec))
            })?;
            let picture = described.medium == medium::PICTURE;
            if picture
                && self.container != "mpegts"
                && described.setup.is_none()
                && matches!(id, codec::Id::H264 | codec::Id::HEVC)
            {
                return Err(cibucan::error::unsupported(&format!(
                    "the picture (`{}`) did not show what it is, and this container says it first",
                    described.codec
                )));
            }
            let parameters = raw::parameters_of(
                id,
                picture.then(|| (described.width.unwrap_or(0), described.height.unwrap_or(0))),
                (described.medium == medium::SOUND).then(|| {
                    (
                        described.sample_rate.unwrap_or(48_000),
                        described.channels.unwrap_or(2),
                    )
                }),
                described.setup.as_ref().map_or(&[][..], AsRef::as_ref),
            )
            .map_err(|why| failed("a track's setup", why))?;
            let mut parameters = parameters;
            let aspect = described
                .pixel_aspect
                .filter(|_| picture)
                .map(|aspect| (aspect.width, aspect.height));
            if let Some(aspect) = aspect {
                raw::set_parameters_pixel_aspect(&mut parameters, aspect);
            }
            if picture && let Some(turn) = described.rotation {
                raw::set_parameters_rotation(&mut parameters, turn);
            }
            let mut stream = output
                .add_stream(encoder::find(codec::Id::None))
                .map_err(|why| failed("a track could not be added", why))?;
            stream.set_parameters(parameters);
            if let Some(aspect) = aspect {
                raw::set_stream_pixel_aspect(&mut stream, aspect);
            }
            stream.set_time_base(self.input_bases[at]);
            if let Some(language) = &described.language {
                let mut metadata = Dictionary::new();
                metadata.set("language", language);
                stream.set_metadata(metadata);
            }
            raw::forget_tag(&mut stream);
        }
        let mut options = Dictionary::new();
        let inputs = || self.inputs.iter().flatten();
        let picture = inputs().any(|input| input.medium == medium::PICTURE);
        let told_by_frames = inputs().any(|input| matches!(input.codec.as_str(), "ac3" | "eac3"));
        for (name, value) in muxer_options(&self.container, &self.writing, picture, told_by_frames)
        {
            options.set(name, &value);
        }
        // One of several sounds that goes quiet or away holds the others back this long, in microseconds, and not
        // the muxer's ten seconds.
        let sounds = inputs().filter(|input| input.medium == medium::SOUND);
        if self.container == "mpegts" && sounds.count() > 1 {
            options.set("max_interleave_delta", "2000000");
        }
        output
            .write_header_with(options)
            .map_err(|why| failed("the container's head could not be written", why))?;
        let mut number = 0;
        for (at, described) in self.inputs.iter().enumerate() {
            if described.is_some() {
                if let Some(stream) = output.stream(number) {
                    self.stream_bases[at] = stream.time_base();
                }
                number += 1;
            }
        }
        self.output = Some(output);
        self.begun = true;
        let waiting: Vec<(u32, Unit)> = self.waiting.drain(..).collect();
        self.waiting_bytes = 0;
        for (input, unit) in waiting {
            self.write(input, &unit)?;
        }
        Ok(())
    }

    fn write(&mut self, input: u32, unit: &Unit) -> Result<(), ProviderError> {
        let at = input as usize;
        if self.inputs[at].is_none() {
            // A track left out: the container began without it.
            return Ok(());
        }
        let number = self.inputs[..at]
            .iter()
            .filter(|described| described.is_some())
            .count();
        let Some(output) = self.output.as_mut() else {
            return Err(cibucan::error::internal("the container is not begun"));
        };
        let mut packet = raw::packet_of(unit);
        if self.container == "mpegts"
            && packet.is_key()
            && let Some(described) = self.inputs[at].as_ref()
            && described.codec == "h264"
            && let Some(setup) = described.setup.as_ref()
            && let Some(made) = packet
                .data()
                .and_then(|data| with_sets(setup.as_ref(), data))
        {
            packet = raw::packet_with(&packet, &made);
        }
        packet.rescale_ts(self.input_bases[at], self.stream_bases[at]);
        let track = &mut self.tracks[at];
        let Some(placed) = packet.dts().or(packet.pts()) else {
            track.untimed = true;
            return Ok(());
        };
        track.timed = true;
        // An encoder's first sound is before the sound begins: before zero, where a clock that is kept begins
        // there. A fragment's time has no sign, and it would be written as the end of time. The first pictures of a
        // film with B pictures are decoded before zero and shown after it: those are written, decoded at zero.
        if self.writing.keeps_clock && placed < 0 {
            if packet.pts().is_none_or(|shown| shown < 0) {
                return Ok(());
            }
            packet.set_dts(Some(0));
        }
        // What is written goes forward, whatever the input did.
        if let Some(last) = track.last
            && packet.dts().is_some_and(|at| at <= last)
        {
            packet.set_dts(Some(last + 1));
            packet.set_pts(packet.pts().map(|shown| shown.max(last + 1)));
        }
        track.last = packet.dts().or(track.last);
        packet.set_stream(number);
        packet.set_position(-1);
        self.timing
            .time(|| packet.write_interleaved(output))
            .map_err(|why| failed("a packet could not be written", why))
    }

    fn room(&self) -> bool {
        self.chunks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ready
            .len()
            < self.chunks_room
    }

    fn finish(&mut self) -> Result<(), ProviderError> {
        if self.finished {
            return Ok(());
        }
        if !self.begun && self.inputs.iter().any(Option::is_some) {
            self.begin()?;
        }
        if let Some(input) = self
            .tracks
            .iter()
            .position(|track| track.untimed && !track.timed)
        {
            return Err(cibucan::error::bad_value(&format!(
                "no packet of track {input} has a time to be written at"
            )));
        }
        if let Some(output) = self.output.as_mut() {
            raw::write_trailer(output)
                .map_err(|why| failed("the container's end could not be written", why))?;
        }
        // Dropping the output flushes what its I/O holds into the chunks.
        self.output = None;
        let mut writer = ChunkWriter(Arc::clone(&self.chunks), Arc::clone(&self.wake));
        let _ = std::io::Write::flush(&mut writer);
        self.finished = true;
        Ok(())
    }
}

impl Part for Join {
    fn state(&self) -> String {
        format!(
            "described {:?} ended {:?} begun {} waiting {} finished {} ready {}",
            self.inputs.iter().map(Option::is_some).collect::<Vec<_>>(),
            self.ended,
            self.begun,
            self.waiting.len(),
            self.finished,
            self.chunks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .ready
                .len()
        )
    }

    fn inputs(&self) -> u32 {
        u32::try_from(self.inputs.len()).unwrap_or(1)
    }

    fn described(&mut self, input: u32, description: &Map) -> Result<(), ProviderError> {
        let packets = PacketDescription::of(description)
            .ok_or_else(|| cibucan::error::bad_value("a container takes packets"))?;
        let at = input as usize;
        if at >= self.inputs.len() {
            return Err(cibucan::error::not_found("no such input"));
        }
        if let Some(now) = &self.inputs[at] {
            // A track is written once: a second description is taken only when what was written still holds.
            if !same_track(now, &packets, self.container == "mpegts") {
                return Err(cibucan::error::unsupported(&format!(
                    "a {} track was written as `{}`: it takes no other codec, setup, size, rate or channels",
                    self.essence, now.codec
                )));
            }
            return Ok(());
        }
        if self.begun {
            // It showed itself after the container began without it.
            return Ok(());
        }
        self.input_bases[at] = rational_of(packets.time_base);
        self.inputs[at] = Some(packets);
        if !self.begun
            && self
                .inputs
                .iter()
                .zip(&self.ended)
                .all(|(described, ended)| described.is_some() || *ended)
        {
            self.begin()?;
        }
        Ok(())
    }

    fn put(&mut self, input: u32, unit: Unit) -> Result<Option<Unit>, ProviderError> {
        if !self.begun {
            // A track far ahead of another waits here until the other is described: bounded by its bytes, not its
            // packets, since a minute of sound is thousands of small packets, and handing them back would stop
            // the split that has to read on to the first picture.
            let len = unit.parts().first().map_or(0, |part| part.len);
            let since = *self
                .waited_since
                .get_or_insert_with(std::time::Instant::now);
            let enough = self.waiting_bytes + len > WAITING_BYTES && !self.waiting.is_empty()
                || self.writing.patience.is_some_and(|(packets, time)| {
                    self.waiting.len() >= packets && since.elapsed() >= time
                });
            if !enough {
                self.waiting_bytes += len;
                self.waiting.push_back((input, unit));
                return Ok(None);
            }
            // A track that has not shown itself by now is left out.
            self.begin()?;
        }
        if !self.room() {
            return Ok(Some(unit));
        }
        self.write(input, &unit)?;
        Ok(None)
    }

    fn end(&mut self, input: u32) -> Result<(), ProviderError> {
        if let Some(ended) = self.ended.get_mut(input as usize) {
            *ended = true;
        }
        if !self.begun
            && self
                .inputs
                .iter()
                .zip(&self.ended)
                .all(|(described, ended)| described.is_some() || *ended)
            && self.inputs.iter().any(Option::is_some)
        {
            self.begin()?;
        }
        if self.ended.iter().all(|ended| *ended) {
            self.finish()?;
        }
        Ok(())
    }

    fn take(&mut self, _output: u32) -> Result<Option<Unit>, ProviderError> {
        let mut chunks = self.chunks.lock().unwrap_or_else(PoisonError::into_inner);
        let full = chunks.ready.pop_front();
        if full.is_some() || !self.writing.prompt {
            return Ok(full);
        }
        Ok(chunks.filling.take())
    }

    fn ended(&self, _output: u32) -> bool {
        self.finished
            && self
                .chunks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .ready
                .is_empty()
    }

    fn describe(&self, _output: u32) -> Option<Map> {
        let mut description = Map::new();
        description.set(cibucan::model::bytes::TYPE, self.essence.as_str());
        Some(description)
    }

    fn timings(&self) -> Vec<Timing> {
        alloc::vec![self.timing.clone()]
    }
}

impl Drop for Join {
    fn drop(&mut self) {
        self.output = None;
        let mut chunks = self.chunks.lock().unwrap_or_else(PoisonError::into_inner);
        chunks.ready.clear();
        chunks.filling = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_aac_frame_as_it_is_broadcast_says_what_a_container_is_told_once() {
        // AAC-LC, 48 kHz, two channels, no check of itself: a header of seven bytes, and `0x11 0x90` for a container.
        let frame = [0xff, 0xf1, 0x4c, 0x80, 0x01, 0x7f, 0xfc, 0x21, 0x10];
        assert_eq!(unframed(&frame), Some((7, [0x11, 0x90])));
        // With a check, two bytes more.
        let checked = [0xff, 0xf0, 0x4c, 0x80, 0x01, 0xbf, 0xfc, 0, 0, 0x21, 0x10];
        assert_eq!(unframed(&checked), Some((9, [0x11, 0x90])));
        // 44.1 kHz and six channels.
        let surround = [0xff, 0xf1, 0x51, 0x80, 0x01, 0x7f, 0xfc, 0x21];
        assert_eq!(unframed(&surround), Some((7, [0x12, 0x30])));
        // What is not a frame, a frame of nothing, and channels that only a longer description gives.
        assert_eq!(unframed(&[0x47, 0x40, 0x00, 0x10, 0, 0, 0, 0]), None);
        assert_eq!(unframed(&frame[..7]), None);
        assert_eq!(
            unframed(&[0xff, 0xf1, 0x4c, 0x00, 0x01, 0x7f, 0xfc, 0x21]),
            None
        );
    }

    /// Whether what came out of `graph` for one `frame` is given back when the next is taken.
    fn given_back<F>(mut graph: filter::Graph, frame: &F, taken: &mut ffmpeg::Frame) -> bool
    where
        F: Clone + core::ops::DerefMut<Target = ffmpeg::Frame>,
    {
        let mut next = |at: i64, taken: &mut ffmpeg::Frame| {
            // The way in keeps what it is given.
            let mut frame = frame.clone();
            frame.set_pts(Some(at * 1024));
            let mut source = graph.get("in").expect("a way in");
            source.source().add(&frame).expect("a frame goes in");
            let mut sink = graph.get("out").expect("a way out");
            raw::next_frame(&mut sink.sink(), taken).expect("a frame comes out");
        };
        next(0, taken);
        let first = raw::Watched::of(taken).expect("it holds something");
        next(1, taken);
        first.is_let_go()
    }

    #[test]
    fn a_frame_that_is_taken_gives_back_the_one_before_it() {
        ffmpeg::init().expect("the libraries");
        // Six channels made two.
        let planar = format::Sample::F32(format::sample::Type::Planar);
        let mut six = frame::Audio::new(planar, 1024, ffmpeg::ChannelLayout::_5POINT1_BACK);
        six.set_rate(48_000);
        let args = "time_base=1/48000:sample_rate=48000:sample_fmt=fltp:channel_layout=5.1";
        let spec = "aformat=channel_layouts=stereo";
        let graph = graph_of("abuffer", args, "abuffersink", spec).expect("a graph");
        let mut two = frame::Audio::empty();
        assert!(given_back(graph, &six, &mut two), "the sound is still held");
        assert_eq!(two.channels(), 2);

        // The layout a system's encoder takes.
        let planes = frame::Video::new(format::Pixel::YUV420P, 640, 360);
        let args = "video_size=640x360:pix_fmt=yuv420p:time_base=1/30720:pixel_aspect=1/1";
        let graph = graph_of("buffer", args, "buffersink", "format=nv12").expect("a graph");
        let mut paired = frame::Video::empty();
        assert!(
            given_back(graph, &planes, &mut paired),
            "the picture is still held"
        );
        assert_eq!(paired.format(), format::Pixel::NV12);
    }

    /// The options of an MP4 of a picture an encoder made, with `change` made to how it is written.
    fn told(change: fn(&mut Writing), picture: bool) -> Vec<(&'static str, String)> {
        let mut writing = Writing::default();
        change(&mut writing);
        muxer_options("mp4", &writing, picture, false)
    }

    #[test]
    fn an_mp4_is_fragmented_at_key_frames_or_by_time_and_told_of_a_clock_it_does_not_begin() {
        let flags = |flags: &str| ("movflags", flags.to_string());
        assert_eq!(
            told(|_| {}, true),
            [flags("frag_keyframe+empty_moov+default_base_moof")]
        );
        assert_eq!(
            told(|writing| writing.keeps_clock = true, true),
            [
                flags("frag_keyframe+empty_moov+default_base_moof+frag_discont"),
                ("avoid_negative_ts", "disabled".to_string()),
            ]
        );
        assert_eq!(
            told(|writing| writing.handed_on = true, true),
            [flags("frag_keyframe+delay_moov+default_base_moof")]
        );
        assert_eq!(
            muxer_options("mp4", &Writing::default(), true, true),
            [flags("frag_keyframe+delay_moov+default_base_moof")]
        );
        // With no picture a fragment is a second at most, and as short as was asked.
        let of = |change, picture| {
            told(change, picture)
                .into_iter()
                .find(|(name, _)| *name == "frag_duration")
                .map(|(_, value)| value)
        };
        assert_eq!(of(|_| {}, false).as_deref(), Some("1000000"));
        assert_eq!(of(|_| {}, true), None);
        let half = |writing: &mut Writing| writing.fragment_ms = Some(500);
        assert_eq!(of(half, true).as_deref(), Some("500000"));
        let long = |writing: &mut Writing| writing.fragment_ms = Some(4000);
        assert_eq!(of(long, false).as_deref(), Some("1000000"));
        assert_eq!(of(long, true).as_deref(), Some("4000000"));
        for container in ["mpegts", "matroska", "adts", "mp3"] {
            assert!(muxer_options(container, &Writing::default(), true, false).is_empty());
        }
    }
}
