//! The thread of a run: every call of Media Foundation's and nearly every call of Direct3D's is made on it, so no
//! slot of the run waits for a driver.
//!
//! It sleeps on events alone: its caller's, the device's when a picture has been copied out, and the device's when
//! it goes away.

#![forbid(unsafe_code)]

use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::string::ToString;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::time::Duration;

use cibucan::Unit;
use cibucan::unit::flags;
use cibucan_media::forms::{PacketDescription, PictureDescription, PictureDetail, request};
use cibucan_media::{TimeBase, Visible};

use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::IMFSample;

use super::flow::{Item, Ready, Shared};
use super::gpu::{Copying, Gpu, Landings, Own};
use super::picture::{self, Crop, Room};
use super::system::{Platform, wait};
use super::transform::{
    Area, Decoded, Frame, Place, Taken, Transform, Wanted, by_decoder, read_memory,
};
use crate::bitstream::{self, Codec, Facts};
use crate::describe::{Device, Shape, pictures};
use crate::fault::Fault;
use crate::packets::{Framing, Packets};

/// Pictures decoded ahead of the caller into memory: on their way out of the device, or waiting to be pulled. The
/// device is asked for the next while one is copied, so it is not idle in between.
const AHEAD: usize = 4;

/// The side of the corner copied to memory of a picture that stays on the device: once it has arrived the picture is
/// decoded, and only then is it given. A driver may leave what it has not finished when its decoder goes.
const CORNER: u32 = 16;

/// How long the device may take over one copy before it is taken for lost.
const LOST: Duration = Duration::from_secs(10);

/// The most packets a decoder may take without giving a picture: above what any holds back, which is 16 pictures of
/// two fields, and a few on their way through the driver. Some take a damaged packet, say nothing of it, and never
/// give a picture again.
const SILENT: u32 = 48;

/// How often in a row a decoder may fail to give a picture for damage before the packets now in it.
const FAILURES: u32 = 32;

/// Where the times given to the decoder begin: above zero, since one decoder makes up its own for a time below it.
const BEGINNING: i128 = 10 * TICKS;

/// Media Foundation's ticks in a second.
const TICKS: i128 = 10_000_000;

/// How a run is opened.
#[derive(Debug, Clone)]
pub(crate) struct Opening {
    pub codec: Codec,
    pub packets: Packets,
    pub to: To,
    /// The adapter to decode on, when one was chosen.
    pub device: Option<alloc::string::String>,
    pub low_latency: bool,
}

/// What decodes, and where the pictures go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum To {
    /// The graphics driver, the pictures copied to memory.
    Memory,
    /// The graphics driver, the pictures left on the device, so many held outside at once.
    Surface { held: u32 },
    /// The processor.
    Software,
}

/// What its stream said of a packet's picture, kept until the picture comes out.
struct Mark {
    /// The packet's number, in the order they came.
    number: u64,
    start: i64,
    length: u64,
    facts: Option<Facts>,
    packets: Arc<PacketDescription>,
    /// A picture shown after its own has come.
    passed: bool,
}

/// A packet read and ready for the decoder, which would not take it yet.
struct Waiting {
    bytes: Vec<u8>,
    ticks: i64,
    length: i64,
}

/// Why the decoder was asked for all it holds, and so what is done once it gave it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drain {
    /// It was not.
    No,
    /// The caller asked: it goes on where it was when its decoder can, else from a packet it can begin at.
    Held,
    /// It lost its place, or another sequence begins, of another size perhaps: it starts over.
    Over,
    /// The stream goes on in another depth.
    Depth(bool),
    /// The input ended.
    End,
}

enum Next {
    Again,
    Sleep,
    Done,
}

/// A picture's place, until its copy has arrived.
struct Placed {
    start: i64,
    length: u64,
    gap: bool,
    crop: Crop,
    detail: PictureDetail,
    description: PictureDescription,
    /// The picture in the decoder's texture, when it is to stay on the device: what was copied out is a corner.
    left: Option<Left>,
}

/// A picture still in its decoder's texture.
struct Left {
    _decoded: IMFSample,
    texture: ID3D11Texture2D,
    slice: u32,
    corner: (u32, u32),
    size: (u32, u32),
    held: u32,
}

pub(crate) struct Worker {
    shared: Arc<Shared>,
    codec: Codec,
    transform: Transform,
    /// It failed, or gives nothing any more: some do not come back from that however they are told to.
    broken: bool,
    wanted: Wanted,
    gpu: Option<Arc<Gpu>>,
    to: To,
    room: Arc<Room>,
    landings: Arc<Landings>,
    /// What the device has yet to finish, in order.
    copies: VecDeque<(Copying, Placed)>,
    /// The decoder is at pictures of another size: it is settled once those of the last are out of its textures.
    changed: bool,
    own: Arc<Own>,
    /// The device passed the first copy since it was last asked whether it had arrived.
    passed: bool,

    packets: Packets,
    facts: Option<Facts>,
    /// The setup its container carried goes before the next packet.
    setup_due: bool,
    /// The sequence headers last given, as they were.
    sequence: Vec<u8>,
    marks: BTreeMap<i64, Mark>,
    first: Option<i64>,
    /// Where the first packet since the decoder last started over lies: pictures shown before it may be left out.
    begun: Option<i64>,
    number: u64,

    /// The decoder may have a picture to give.
    may_have: bool,
    drain: Drain,
    /// A packet taken from the caller, to be read once the drain is over.
    next: Option<Unit>,
    waiting: Option<Waiting>,
    /// The packets since the last that nothing looks back past, with its number, until one of their pictures comes.
    kept: Option<(u64, VecDeque<Waiting>)>,
    /// Those a decoder took and said nothing of, for the one in its place; then it is asked for all it holds, again.
    again: VecDeque<Waiting>,
    then: Drain,
    /// It lost its place, and skips to a packet it can begin at.
    skipping: bool,
    /// It left pictures out and did not say so: it is replaced at the next packet one can begin at.
    lossy: bool,
    asked: bool,
    /// Something is missing before the picture of the packet of this number.
    gap: Option<u64>,

    given: Option<PictureDescription>,
    /// Packets that came.
    came: u64,
    /// Packets given since the last picture.
    silent: u32,
    failures: u32,
    out: u64,

    /// Last, so it is dropped last: `copies` may hold the last of the device, and samples of Media Foundation's, which
    /// go before it is shut down.
    platform: Arc<Platform>,
}

impl Worker {
    pub(crate) fn open(shared: &Arc<Shared>, opening: Opening) -> Result<Worker, Fault> {
        let platform = Platform::start()?;
        let gpu = match opening.to {
            To::Software => None,
            To::Memory | To::Surface { .. } => {
                Some(Arc::new(Gpu::open(&platform, opening.device.as_deref())?))
            }
        };
        let said = &opening.packets.said;
        let wanted = Wanted {
            codec: opening.codec,
            size: size_of_first(said.width, said.height),
            low_latency: opening.low_latency,
        };
        let transform = Transform::open(&platform, gpu.as_ref(), wanted)?;
        Ok(Worker {
            room: Arc::new(Room::new(Arc::clone(&shared.wake))),
            shared: Arc::clone(shared),
            codec: opening.codec,
            transform,
            broken: false,
            wanted,
            platform,
            gpu,
            to: opening.to,
            landings: Arc::new(Landings::default()),
            copies: VecDeque::new(),
            changed: false,
            own: Arc::default(),
            passed: false,
            facts: None,
            setup_due: opening.packets.opening.is_some(),
            packets: opening.packets,
            sequence: Vec::new(),
            marks: BTreeMap::new(),
            first: None,
            begun: None,
            number: 0,
            may_have: false,
            drain: Drain::No,
            next: None,
            waiting: None,
            kept: None,
            again: VecDeque::new(),
            then: Drain::No,
            skipping: false,
            lossy: false,
            asked: false,
            gap: None,
            given: None,
            came: 0,
            silent: 0,
            failures: 0,
            out: 0,
        })
    }

    /// Runs until its input ended and its pictures are out, it is stopped, or it fails.
    pub(crate) fn run(&mut self) -> Result<(), Fault> {
        loop {
            match self.step()? {
                Next::Again => {}
                Next::Sleep => self.sleep()?,
                Next::Done => return Ok(()),
            }
        }
    }

    fn step(&mut self) -> Result<Next, Fault> {
        if self.shared.stopped() {
            return Ok(Next::Done);
        }
        self.land()?;
        if self.changed {
            if !self.copies.is_empty() {
                return Ok(Next::Sleep);
            }
            self.changed = false;
            self.transform
                .settle(self.facts.map(|facts| facts.bits > 8))?;
        }
        if self.may_have {
            if !self.has_room() {
                return Ok(Next::Sleep);
            }
            self.take()?;
            return Ok(Next::Again);
        }
        // A decoder made again leaves what its driver has not finished: those pictures would be empty.
        if self.drain != Drain::No && !self.copies.is_empty() {
            return Ok(Next::Sleep);
        }
        // The decoder gave all it has for what it was given.
        if self.drain != Drain::No && self.give_again()? {
            return Ok(Next::Again);
        }
        match core::mem::replace(&mut self.drain, Drain::No) {
            Drain::No => {}
            Drain::Held => {
                self.skipping = !self.transform.keeps();
                return Ok(Next::Again);
            }
            Drain::Over => self.start_over()?,
            Drain::Depth(ten) => self.transform.settle(Some(ten))?,
            Drain::End => {
                self.judge()?;
                return Ok(Next::Done);
            }
        }
        if let Some(waiting) = self.waiting.take() {
            self.feed(waiting, true)?;
            return Ok(Next::Again);
        }
        if let Some(waiting) = self.again.pop_front() {
            self.feed(waiting, false)?;
            return Ok(Next::Again);
        }
        if self.then != Drain::No {
            let then = core::mem::replace(&mut self.then, Drain::No);
            self.begin(then)?;
            return Ok(Next::Again);
        }
        if let Some(unit) = self.next.take() {
            self.packet(unit)?;
            return Ok(Next::Again);
        }
        match self.shared.next() {
            Some(Item::Packet(unit)) => {
                self.came += 1;
                self.packet(unit)?;
            }
            Some(Item::Described(said)) => self.described(*said)?,
            Some(Item::GiveHeld) => self.begin(Drain::Held)?,
            None if self.shared.ended() => self.begin(Drain::End)?,
            None => return Ok(Next::Sleep),
        }
        Ok(Next::Again)
    }

    fn sleep(&mut self) -> Result<(), Fault> {
        let mut events = alloc::vec![&*self.shared.wake];
        if let Some(gpu) = &self.gpu {
            events.push(gpu.removed());
        }
        let most = self.copies.front().map(|(copying, _)| {
            events.push(copying.done());
            LOST
        });
        match (wait(&events, most), &self.gpu) {
            (Some(1), Some(gpu)) => {
                gpu.alive()?;
                Err(Fault::gone(format!(
                    "the graphics device `{}` went away",
                    gpu.name
                )))
            }
            (Some(2), _) => {
                self.passed = true;
                Ok(())
            }
            (Some(_), _) => Ok(()),
            (None, Some(gpu)) => {
                gpu.alive()?;
                Err(Fault::gone(format!(
                    "the graphics device `{}` did not hand over a picture in {} seconds",
                    gpu.name,
                    LOST.as_secs()
                )))
            }
            (None, None) => Err(Fault::internal("the system could not wait".to_string())),
        }
    }

    fn has_room(&self) -> bool {
        match self.to {
            To::Memory | To::Software => self.copies.len() + self.shared.ready() < AHEAD,
            To::Surface { held } => {
                let coming = self.copies.len();
                coming < AHEAD && self.room.out() + (coming as u32) < held
            }
        }
    }

    // ---- into the decoder

    /// Asks the decoder for all it holds; [`step`](Worker::step) goes on with `why` once it gave it.
    fn begin(&mut self, why: Drain) -> Result<(), Fault> {
        self.transform.drain()?;
        self.drain = why;
        self.may_have = true;
        Ok(())
    }

    /// After damage a decoder may take whole packets, say nothing, and not give their pictures even when asked for all
    /// it holds: another is made, and given them once more. False when there are none.
    fn give_again(&mut self) -> Result<bool, Fault> {
        let Some((_, mut packets)) = self.kept.take() else {
            return Ok(false);
        };
        let Some(first) = packets.front_mut() else {
            return Ok(false);
        };
        if let Some(opening) = &self.packets.opening
            && bitstream::facts(self.codec, &first.bytes).is_none()
        {
            first.bytes = joined(self.codec, opening, &first.bytes);
        }
        self.transform = Transform::open(&self.platform, self.gpu.as_ref(), self.wanted)?;
        self.broken = false;
        self.silent = 0;
        self.again = packets;
        self.then = core::mem::replace(&mut self.drain, Drain::No);
        Ok(true)
    }

    fn start_over(&mut self) -> Result<(), Fault> {
        if core::mem::take(&mut self.broken) {
            self.transform = Transform::open(&self.platform, self.gpu.as_ref(), self.wanted)?;
        } else {
            self.transform.flush()?;
        }
        self.marks.clear();
        self.begun = None;
        self.lossy = false;
        self.silent = 0;
        self.setup_due = self.packets.opening.is_some();
        Ok(())
    }

    fn described(&mut self, said: PacketDescription) -> Result<(), Fault> {
        let before = self.packets.said.setup.clone();
        let opening = self.packets.opening.take();
        self.packets = Packets::read(self.codec, said)?;
        if self.packets.said.setup == before {
            // What the stream itself carried last still stands.
            self.packets.opening = opening;
        } else {
            self.setup_due = self.packets.opening.is_some();
            self.facts = None;
        }
        Ok(())
    }

    /// The decoder lost its place: what it still holds is given, and then nothing until a packet it can begin at,
    /// which is asked for.
    fn lost(&mut self) -> Result<(), Fault> {
        self.skipping = true;
        self.again.clear();
        self.missing(self.number);
        self.ask();
        // Asked for all it holds already, it lost its place in that too: there is nothing more to have.
        if !matches!(self.drain, Drain::End | Drain::Over) && self.begin(Drain::Over).is_ok() {
            return Ok(());
        }
        self.may_have = false;
        if self.drain != Drain::End {
            self.drain = Drain::Over;
        }
        Ok(())
    }

    /// What the decoder still holds is given, and then it starts over with `unit`.
    fn start_over_at(&mut self, unit: Unit) -> Result<(), Fault> {
        self.next = Some(unit);
        if self.begin(Drain::Over).is_err() {
            self.alive()?;
            self.broken = true;
            self.drain = Drain::Over;
        }
        Ok(())
    }

    fn missing(&mut self, before: u64) {
        self.gap = Some(self.gap.map_or(before, |gap| gap.min(before)));
    }

    fn ask(&mut self) {
        if !self.asked {
            self.asked = true;
            self.shared.ask(request::KEY_FRAME);
        }
    }

    fn packet(&mut self, unit: Unit) -> Result<(), Fault> {
        if unit.parts().is_empty() {
            return Ok(());
        }
        let (Some(bytes), 1) = (unit.bytes(0), unit.parts().len()) else {
            return Err(Fault::bad_value(
                "a coded packet is one run of bytes in memory".to_string(),
            ));
        };
        if bytes.is_empty() {
            return Ok(());
        }
        if self.packets.framing == Framing::Unstated {
            self.packets.framing = Framing::of_packet(self.codec, bytes)?;
        }
        let mut stream = Vec::with_capacity(bytes.len() + 64);
        let whole = match self.packets.framing {
            Framing::Lengths(size) => bitstream::with_start_codes(bytes, size, &mut stream),
            _ => {
                stream.extend_from_slice(bytes);
                bitstream::is_whole(self.codec, bytes)
            }
        };
        let own = bitstream::facts(self.codec, &stream);
        // A stream states its sequence again only where it can be begun, whether or not its packet is marked so.
        let begins = unit.flags() & flags::BEGINS != 0 || own.is_some();
        if unit.flags() & flags::GAP != 0 && !begins {
            self.skipping = true;
        }
        if !whole {
            drop(unit);
            return self.lost();
        }
        if self.skipping && !begins {
            self.missing(self.number);
            self.ask();
            return Ok(());
        }
        if begins {
            self.asked = false;
        }
        if self.skipping || (self.lossy && begins) {
            self.skipping = false;
            self.broken |= self.lossy;
            return self.start_over_at(unit);
        }
        if own.is_some() {
            let sequence = bitstream::sequences(self.codec, &stream);
            let another = sequence != self.sequence;
            let first = core::mem::replace(&mut self.sequence, sequence).is_empty();
            if another && !first {
                return self.start_over_at(unit);
            }
        }
        let headers = if own.is_some() {
            bitstream::headers(self.codec, &stream)
        } else {
            Vec::new()
        };
        let opening = self.packets.opening.as_deref().filter(|_| self.setup_due);
        let stated =
            own.or_else(|| opening.and_then(|opening| bitstream::facts(self.codec, opening)));
        if let Some(stated) = stated {
            if let Err(why) = self.allow(&stated) {
                // Read where no picture can begin, it is damage and not another stream.
                if self.out > 0 && unit.flags() & flags::BEGINS == 0 {
                    drop(unit);
                    return self.lost();
                }
                return Err(why);
            }
            self.facts = Some(stated);
            // This decoder offers both depths whatever its stream, and says nothing when it is the other.
            let ten = stated.bits > 8;
            if self.codec == Codec::Av1 && ten != self.transform.frame.ten {
                self.next = Some(unit);
                return self.begin(Drain::Depth(ten));
            }
        }
        if let Some(opening) = opening {
            // The packet's own wins.
            if own.is_none() {
                stream = joined(self.codec, opening, &stream);
            }
            self.setup_due = false;
        }
        if own.is_some() {
            // A stream may carry them once: they are kept for a decoder that starts over.
            self.packets.opening = Some(headers);
        }
        if bitstream::cuts(self.codec, &stream) {
            self.kept = Some((self.number, VecDeque::new()));
        }
        let waiting = self.mark(&unit, stream);
        drop(unit);
        self.feed(waiting, false)
    }

    /// Refuses a stream no decoder here gives whole.
    fn allow(&self, facts: &Facts) -> Result<(), Fault> {
        let most = if self.codec == Codec::H264 { 8 } else { 10 };
        if facts.half_colour && facts.bits <= most {
            return Ok(());
        }
        Err(Fault::unsupported(format!(
            "Media Foundation decodes {} at 4:2:0 and up to {most} bits, and this stream is {}at {} bits",
            self.codec.spoken(),
            if facts.half_colour { "" } else { "not 4:2:0, " },
            facts.bits
        )))
    }

    /// The packet with a time of its own, by which its picture is known when it comes out.
    fn mark(&mut self, unit: &Unit, bytes: Vec<u8>) -> Waiting {
        let base = self.packets.said.time_base;
        let first = *self.first.get_or_insert(unit.start());
        self.begun.get_or_insert(unit.start());
        let since = i128::from(unit.start()) - i128::from(first);
        let mut ticks = i64::try_from(ticks_of(since, base) + BEGINNING).unwrap_or(i64::MAX / 2);
        while self.marks.contains_key(&ticks) {
            ticks += 1;
        }
        self.marks.insert(
            ticks,
            Mark {
                number: self.number,
                start: unit.start(),
                length: unit.length(),
                facts: self.facts,
                packets: Arc::clone(&self.packets.said),
                passed: false,
            },
        );
        self.number += 1;
        Waiting {
            bytes,
            ticks,
            length: i64::try_from(ticks_of(unit.length().into(), base)).unwrap_or(0),
        }
    }

    fn feed(&mut self, waiting: Waiting, again: bool) -> Result<(), Fault> {
        match self
            .transform
            .feed(&waiting.bytes, waiting.ticks, waiting.length)
        {
            Ok(true) => {
                if let Some((_, packets)) = &mut self.kept {
                    packets.push_back(waiting);
                }
                self.may_have = true;
                self.silent += 1;
                if self.silent > SILENT {
                    self.broken = true;
                    return self.lost();
                }
                Ok(())
            }
            Ok(false) if again => Err(Fault::internal(format!(
                "{} takes no input and gives no picture",
                self.transform.name
            ))),
            Ok(false) => {
                self.waiting = Some(waiting);
                self.may_have = true;
                Ok(())
            }
            Err(_) => {
                self.alive()?;
                self.marks.remove(&waiting.ticks);
                self.broken = true;
                self.lost()
            }
        }
    }

    fn alive(&self) -> Result<(), Fault> {
        self.gpu.as_ref().map_or(Ok(()), |gpu| gpu.alive())
    }

    // ---- out of the decoder

    fn take(&mut self) -> Result<(), Fault> {
        match self.transform.take() {
            Ok(Taken::Picture(decoded)) => self.picture(decoded),
            Ok(Taken::Nothing) => {
                self.may_have = false;
                Ok(())
            }
            Ok(Taken::Changed) => {
                self.changed = true;
                Ok(())
            }
            Err(_) => {
                self.alive()?;
                // Some decode ahead and tell of damage late: packets that look back past none of it still give theirs.
                if let Some((from, _)) = self.kept
                    && self.failures < FAILURES
                {
                    self.failures += 1;
                    self.lossy = true;
                    self.missing(from);
                    return Ok(());
                }
                self.broken = true;
                self.lost()
            }
        }
    }

    fn picture(&mut self, decoded: Decoded) -> Result<(), Fault> {
        self.silent = 0;
        self.failures = 0;
        let mark = self.marks.remove(&decoded.ticks);
        if let Some(mark) = &mark {
            self.kept.take_if(|(from, _)| mark.number >= *from);
            // Packets that gave no picture of their own: the second field of one, or a damaged one.
            let old = mark.number.saturating_sub(64);
            self.marks.retain(|_, mark| mark.number >= old);
            if self.left_out(mark.start) {
                self.lossy = true;
                self.missing(mark.number);
            }
        }
        if decoded.corrupt {
            self.missing(0);
            self.ask();
            return Ok(());
        }
        let mark = mark.unwrap_or_else(|| Mark {
            number: self.number,
            start: self.place_of(decoded.ticks),
            length: 0,
            facts: self.facts,
            packets: Arc::clone(&self.packets.said),
            passed: false,
        });
        let frame = self.transform.frame;
        if !frame.ten && mark.facts.is_some_and(|facts| facts.bits > 8) {
            return Err(Fault::unsupported(format!(
                "{} gives 8 bits of a stream of more",
                self.transform.name
            )));
        }
        let detail = PictureDetail {
            interlaced: u8::from(decoded.interlaced),
            top_first: u8::from(decoded.top_first),
            repeat: u8::from(decoded.repeat),
            duration: i64::try_from(mark.length).unwrap_or(0),
            ..PictureDetail::default()
        };
        let (inner, visible) = handed_on(&frame);
        let sample = if frame.ten { 2 } else { 1 };
        let crop = Crop {
            skip: inner.left as usize * sample,
            above: inner.top as usize,
            row: inner.width as usize * sample,
            pair: 2 * sample,
            rows: inner.height as usize,
        };
        let shape = Shape {
            width: inner.width,
            height: inner.height,
            visible,
            ten: frame.ten,
        };
        let placed = |worker: &mut Worker, device: Option<&Device>| Placed {
            start: mark.start,
            length: mark.length,
            gap: worker.gap.take_if(|gap| *gap <= mark.number).is_some(),
            crop,
            detail,
            description: pictures(&mark.packets, mark.facts.as_ref(), shape, device),
            left: None,
        };
        match (decoded.place, self.gpu.clone(), self.to) {
            (Place::Memory(buffer), None, _) => {
                let unit = read_memory(&buffer, |bytes| {
                    picture::copied(bytes, frame.stride, frame.height as usize, crop, &detail)
                });
                let unit = unit.ok().flatten().ok_or_else(|| self.short())?;
                let placed = placed(self, None);
                self.give(unit, placed);
                Ok(())
            }
            (Place::Texture { texture, slice }, Some(gpu), to) => {
                if !by_decoder(&texture) {
                    return Err(self.not_the_driver(&gpu));
                }
                let To::Surface { held } = to else {
                    let copying = self.landings.copy(&gpu, &texture, slice, None)?;
                    let placed = placed(self, None);
                    self.copies.push_back((copying, placed));
                    return Ok(());
                };
                // Colour is at half of both: a picture of an odd size is in a texture one larger.
                let size = (
                    inner.width.next_multiple_of(2),
                    inner.height.next_multiple_of(2),
                );
                let device = Device {
                    luid: gpu.luid.clone(),
                    held,
                };
                let corner = (inner.left, inner.top);
                let copying = self.landings.copy(&gpu, &texture, slice, Some(CORNER))?;
                let mut placed = placed(self, Some(&device));
                placed.left = Some(Left {
                    _decoded: decoded.sample,
                    texture,
                    slice,
                    corner,
                    size,
                    held,
                });
                self.copies.push_back((copying, placed));
                Ok(())
            }
            (Place::Memory(_), Some(gpu), _) => Err(self.not_the_driver(&gpu)),
            (Place::Texture { .. }, None, _) => Err(Fault::internal(
                "a picture on a device this run did not give".to_string(),
            )),
        }
    }

    /// Whether pictures shown before the one at `start`, which has come, will not: they come in the order they are
    /// shown. A single one may be the second field of another.
    fn left_out(&mut self, start: i64) -> bool {
        let begun = self.begun.unwrap_or(start);
        let mut count = 0;
        for mark in self.marks.values_mut() {
            if !mark.passed && mark.start < start && mark.start > begun {
                mark.passed = true;
                count += 1;
            }
        }
        count > 1
    }

    /// A decoder may fall back to the processor and not say so; what it gave then is never passed off as the
    /// driver's.
    fn not_the_driver(&self, gpu: &Gpu) -> Fault {
        Fault::unsupported(format!(
            "{} decoded this stream on the processor and not through the driver of `{}`",
            self.transform.name, gpu.name
        ))
    }

    fn short(&self) -> Fault {
        Fault::internal(format!(
            "{} gave a picture smaller than it said",
            self.transform.name
        ))
    }

    /// Hands on the copies that have arrived, in order.
    fn land(&mut self) -> Result<(), Fault> {
        while let Some((copying, placed)) = self.copies.pop_front() {
            match copying.arrived()? {
                Ok(landed) => {
                    self.passed = false;
                    let unit = match (&placed.left, &self.gpu) {
                        (Some(left), Some(gpu)) => {
                            let picture = self.own.copy(
                                gpu,
                                &left.texture,
                                left.slice,
                                left.corner,
                                left.size,
                                left.held,
                            )?;
                            picture::on_device(picture, &self.room, &placed.detail)
                        }
                        _ => picture::in_memory(landed, placed.crop, &placed.detail)
                            .ok_or_else(|| self.short())?,
                    };
                    self.give(unit, placed);
                }
                Err(copying) => {
                    if core::mem::take(&mut self.passed) {
                        // The device was past it and it is still not to be read: wait for it to be past once more.
                        copying.arm()?;
                    }
                    self.copies.push_front((copying, placed));
                    break;
                }
            }
        }
        Ok(())
    }

    fn give(&mut self, mut unit: Unit, placed: Placed) {
        unit.set_place(placed.start, placed.length);
        let gap = if placed.gap { flags::GAP } else { 0 };
        unit.set_flags(unit.flags() | flags::BEGINS | gap);
        let changed = self.given.as_ref() != Some(&placed.description);
        let description = changed.then(|| placed.description.to_map());
        if changed {
            self.given = Some(placed.description);
        }
        self.out += 1;
        self.shared.give(Ready { unit, description });
    }

    fn judge(&self) -> Result<(), Fault> {
        if self.came > 0 && self.out == 0 {
            return Err(Fault::bad_value(format!(
                "no picture could be decoded: {} found none in {} packets of {}",
                self.transform.name,
                self.came,
                self.codec.spoken()
            )));
        }
        Ok(())
    }

    /// The place `ticks` stands for, for a picture whose decoder changed the time it was given.
    fn place_of(&self, ticks: i64) -> i64 {
        let base = self.packets.said.time_base;
        let since = (i128::from(ticks) - BEGINNING) * i128::from(base.den)
            / (i128::from(base.num.max(1)) * TICKS);
        i64::try_from(i128::from(self.first.unwrap_or(0)) + since).unwrap_or(0)
    }
}

/// The part of a coded picture that is handed on, and the part of that to be shown, when it is not all of it. Colour
/// is at half of both directions, so a picture that begins at an odd place cannot be cut out: all of it is handed on.
fn handed_on(frame: &Frame) -> (Area, Option<Visible>) {
    let area = frame.area;
    if area.left.is_multiple_of(2) && area.top.is_multiple_of(2) {
        return (area, None);
    }
    let whole = Area {
        left: 0,
        top: 0,
        width: frame.width,
        height: frame.height,
    };
    let visible = Visible {
        left: area.left,
        top: area.top,
        width: area.width,
        height: area.height,
    };
    (whole, Some(visible))
}

fn ticks_of(places: i128, base: TimeBase) -> i128 {
    places * i128::from(base.num) * TICKS / i128::from(base.den.max(1))
}

/// The size a decoder is opened with: what is described, or a common one, which its stream corrects.
fn size_of_first(width: Option<u32>, height: Option<u32>) -> (u32, u32) {
    match (width, height) {
        (Some(width), Some(height)) if (16..=16384).contains(&width.min(height)) => (width, height),
        _ => (1920, 1080),
    }
}

/// `opening` before `packet`, after the mark a packet may begin with: before it, a decoder would take it for a
/// picture of its own, and give the time of the packet to that.
fn joined(codec: Codec, opening: &[u8], packet: &[u8]) -> Vec<u8> {
    let at = bitstream::mark(codec, packet);
    [&packet[..at], opening, &packet[at..]].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_picture_that_begins_at_an_odd_place_is_handed_on_with_more_around_it() {
        let of = |left, top, width, height| {
            let area = Area {
                left,
                top,
                width,
                height,
            };
            let frame = Frame {
                width: 640,
                height: 368,
                area,
                ..Frame::default()
            };
            (area, handed_on(&frame))
        };
        for (area, given) in [of(0, 0, 640, 368), of(0, 0, 639, 367), of(16, 34, 601, 300)] {
            assert_eq!(given, (area, None));
        }
        let (_, (given, visible)) = of(15, 34, 601, 300);
        assert_eq!((given.left, given.top), (0, 0));
        assert_eq!((given.width, given.height), (640, 368));
        let visible = visible.expect("a part of it");
        assert_eq!((visible.left, visible.top), (15, 34));
        assert_eq!((visible.width, visible.height), (601, 300));
    }
}
