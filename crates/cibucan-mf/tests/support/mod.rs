//! Streams made while a test runs: pictures computed from their number, coded by the system's own encoders. The
//! repository carries no coded file.
//!
//! H.264 comes from Media Foundation's software encoder, which every desktop Windows has; HEVC and AV1 from whatever
//! encoder the machine's driver registers, and are absent where there is none.
#![allow(unsafe_code, dead_code)]

pub mod drive;
pub mod exact;
pub mod surface;

use core::mem::ManuallyDrop;

use cibucan::Unit;
use cibucan::model::Described;
use cibucan::unit::{flags, unit_of_vec};
use cibucan_media::formats::medium;
use cibucan_media::forms::{PACKETS, framing};
use cibucan_media::{PacketDescription, TimeBase};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface};

/// What the pictures show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Content {
    /// A gradient that moves, with a block that crosses it: smooth, so a coded picture stays close to its source.
    Moving,
    /// The same picture every time.
    Still,
    /// Detail that changes everywhere, every picture.
    Busy,
}

/// A stream to make.
#[derive(Debug, Clone, Copy)]
pub struct Make {
    pub codec: &'static str,
    pub width: u32,
    pub height: u32,
    pub pictures: usize,
    pub content: Content,
    /// Pictures from one a decoder can begin at to the next.
    pub group: u32,
    /// Pictures coded from both sides, in a row.
    pub both_sides: u32,
    pub bits_per_second: u32,
}

impl Make {
    pub fn new(codec: &'static str, width: u32, height: u32, pictures: usize) -> Make {
        Make {
            codec,
            width,
            height,
            pictures,
            content: Content::Moving,
            group: 10,
            both_sides: 0,
            bits_per_second: (width * height * 6).clamp(2_000_000, 60_000_000),
        }
    }
}

/// One coded picture.
#[derive(Debug, Clone)]
pub struct Packet {
    pub bytes: Vec<u8>,
    /// Its place among the pictures as shown.
    pub start: i64,
    /// Its place among the pictures as coded.
    pub order: i64,
    pub begins: bool,
}

#[derive(Debug, Clone)]
pub struct Stream {
    pub make: Make,
    pub packets: Vec<Packet>,
}

/// Pictures a second, in every stream here: the time base is one picture.
pub const RATE: u32 = 30;

impl Stream {
    /// Its description, saying only what a source of packets knows: neither size nor colour.
    pub fn description(&self) -> PacketDescription {
        PacketDescription {
            codec: self.make.codec.to_string(),
            medium: medium::PICTURE.to_string(),
            time_base: TimeBase::of(1, RATE),
            framing: (self.make.codec != "av1").then(|| framing::ANNEX_B.to_string()),
            ..PacketDescription::default()
        }
    }

    pub fn described(&self) -> Described {
        described(&self.description())
    }

    /// Its packets as units, fresh.
    pub fn units(&self) -> Vec<Unit> {
        self.packets.iter().map(unit_of).collect()
    }
}

pub fn described(packets: &PacketDescription) -> Described {
    Described {
        form: PACKETS.to_string(),
        description: packets.to_map(),
    }
}

pub fn unit_of(packet: &Packet) -> Unit {
    let mut unit = unit_of_vec(packet.bytes.clone());
    unit.set_place(packet.start, 1);
    unit.set_order(packet.order);
    unit.set_flags(if packet.begins { flags::BEGINS } else { 0 });
    unit
}

/// `stream`, of AV1, saying it is of another size of as many blocks: what its encoder would not be asked for.
pub fn resized(stream: &Stream, width: u32, height: u32) -> Stream {
    let make = stream.make;
    let long = |value: u32| (value - 1).ilog2() + 1;
    // The sequence header has the bits of each less one, then each less one.
    let (across, down) = (long(make.width), long(make.height));
    let field = |width: u32, height: u32| {
        let lengths = u64::from((across - 1) << 4 | (down - 1));
        let sizes = u64::from(width - 1) << down | u64::from(height - 1);
        lengths << (across + down) | sizes
    };
    let bits = (8 + across + down) as usize;
    let (from, to) = (field(make.width, make.height), field(width, height));
    let mut out = stream.clone();
    let first = &mut out.packets[0].bytes;
    let bit = |bytes: &[u8], at: usize| u64::from(bytes[at / 8] >> (7 - at % 8) & 1);
    let read = |bytes: &[u8], at| (at..at + bits).fold(0, |all, at| all << 1 | bit(bytes, at));
    // It is in the first bytes, after the unit that marks a picture.
    let found: Vec<usize> = (0..256).filter(|at| read(first, *at) == from).collect();
    let [at] = found[..] else {
        panic!("the size is there once, not at {found:?}");
    };
    for place in 0..bits {
        let (byte, shift) = ((at + place) / 8, 7 - (at + place) % 8);
        let one = (to >> (bits - 1 - place) & 1) as u8;
        first[byte] = first[byte] & !(1 << shift) | one << shift;
    }
    out.make = Make {
        width,
        height,
        ..make
    };
    out
}

/// Picture `at` of `content`: light then colour, 8 bits a sample, packed tight.
pub fn picture(content: Content, width: u32, height: u32, at: usize) -> Vec<u8> {
    let (width, height) = (width as usize, height as usize);
    let mut out = vec![0u8; width * height * 3 / 2];
    let at = if content == Content::Still { 0 } else { at };
    let (light, colour) = out.split_at_mut(width * height);
    for (y, row) in light.chunks_exact_mut(width).enumerate() {
        for (x, sample) in row.iter_mut().enumerate() {
            *sample = match content {
                Content::Busy => {
                    let mixed = (x as u32 / 2)
                        .wrapping_mul(0x9E37_79B1)
                        .wrapping_add((y as u32 / 2).wrapping_mul(0x85EB_CA77))
                        .wrapping_add((at as u32).wrapping_mul(0xC2B2_AE3D));
                    40 + ((mixed ^ (mixed >> 15)).wrapping_mul(0x2C1B_3C6D) >> 25) as u8
                }
                _ => (40 + (x * 100 / width + y * 60 / height + at * 2) % 170) as u8,
            };
        }
    }
    if content == Content::Moving {
        let side = (height / 4).max(16);
        let left = (at * 8) % (width - side);
        for row in light.chunks_exact_mut(width).skip(side).take(side) {
            row[left..left + side].fill(200);
        }
    }
    for (y, row) in colour.chunks_exact_mut(width).enumerate() {
        for (x, pair) in row.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            pair[0] = (90 + x * 2 * 60 / width + at) as u8;
            pair[1] = (160 - (y * 2 * 60 / height).min(100)) as u8;
        }
    }
    out
}

fn why<T>(what: &str, answer: windows::core::Result<T>) -> Result<T, String> {
    answer.map_err(|error| format!("{what}: {error}"))
}

fn subtype(codec: &str) -> GUID {
    match codec {
        "h264" => MFVideoFormat_H264,
        "hevc" => MFVideoFormat_HEVC,
        _ => MFVideoFormat_AV1,
    }
}

fn media_type(make: &Make, subtype: &GUID) -> Result<IMFMediaType, String> {
    // SAFETY: plain calls on a media type of our own.
    unsafe {
        let kind = why("a media type", MFCreateMediaType())?;
        why("major", kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video))?;
        why("subtype", kind.SetGUID(&MF_MT_SUBTYPE, subtype))?;
        let size = (u64::from(make.width) << 32) | u64::from(make.height);
        why("size", kind.SetUINT64(&MF_MT_FRAME_SIZE, size))?;
        why(
            "rate",
            kind.SetUINT64(&MF_MT_FRAME_RATE, (u64::from(RATE) << 32) | 1),
        )?;
        why(
            "aspect",
            kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1),
        )?;
        let progressive = MFVideoInterlace_Progressive.0 as u32;
        why("scan", kind.SetUINT32(&MF_MT_INTERLACE_MODE, progressive))?;
        Ok(kind)
    }
}

fn encoders(make: &Make) -> Result<Vec<IMFTransform>, String> {
    if make.codec == "h264" {
        // SAFETY: the class is Media Foundation's own H.264 encoder.
        let encoder =
            unsafe { CoCreateInstance(&CLSID_MSH264EncoderMFT, None, CLSCTX_INPROC_SERVER) };
        return Ok(vec![why("the software H.264 encoder", encoder)?]);
    }
    let info = |guid| MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: guid,
    };
    let gives = info(subtype(make.codec));
    let mut list: *mut Option<IMFActivate> = core::ptr::null_mut();
    let mut count = 0;
    let mut found = Vec::new();
    // SAFETY: the array is Media Foundation's, read once each and freed as it asks.
    unsafe {
        why(
            "listing encoders",
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                None,
                Some(&gives),
                &mut list,
                &mut count,
            ),
        )?;
        for at in 0..count as usize {
            if let Some(activate) = list.add(at).read()
                && let Ok(encoder) = activate.ActivateObject::<IMFTransform>()
            {
                found.push(encoder);
            }
        }
        CoTaskMemFree(Some(list.cast_const().cast()));
    }
    Ok(found)
}

/// The stream `make` says, coded; why not, where this machine has no encoder for it.
pub fn encode(make: Make) -> Result<Stream, String> {
    // SAFETY: COM may be started already, in either way; Media Foundation is started once for each stream made.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        why("Media Foundation", MFStartup(MF_VERSION, MFSTARTUP_FULL))?;
    }
    let mut last = format!("no encoder of {} here", make.codec);
    for encoder in encoders(&make)? {
        match encode_with(&encoder, &make) {
            Ok(mut packets) => {
                // Coded from both sides, an encoder may count from later than it was given.
                let first = packets.iter().map(|packet| packet.start).min().unwrap_or(0);
                for packet in &mut packets {
                    packet.start -= first;
                }
                return Ok(Stream { make, packets });
            }
            Err(error) => last = error,
        }
    }
    Err(last)
}

fn encode_with(encoder: &IMFTransform, make: &Make) -> Result<Vec<Packet>, String> {
    // SAFETY: the encoder is ours alone; each call's pointers live across it.
    unsafe {
        let attributes = encoder.GetAttributes();
        let waits = attributes
            .as_ref()
            .is_ok_and(|have| have.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0);
        if waits && let Ok(attributes) = &attributes {
            why(
                "unlocking the encoder",
                attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1),
            )?;
        }
        if let Ok(api) = encoder.cast::<ICodecAPI>() {
            let _ = api.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(make.group));
            let _ = api.SetValue(
                &CODECAPI_AVEncMPVDefaultBPictureCount,
                &VARIANT::from(make.both_sides),
            );
        }
        let out = media_type(make, &subtype(make.codec))?;
        why(
            "rate",
            out.SetUINT32(&MF_MT_AVG_BITRATE, make.bits_per_second),
        )?;
        if make.codec == "h264" {
            let main = eAVEncH264VProfile_Main.0 as u32;
            why("profile", out.SetUINT32(&MF_MT_MPEG2_PROFILE, main))?;
        }
        why("the encoder's output", encoder.SetOutputType(0, &out, 0))?;
        let input = media_type(make, &MFVideoFormat_NV12)?;
        why("the encoder's input", encoder.SetInputType(0, &input, 0))?;
        why(
            "begin",
            encoder.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0),
        )?;
        why(
            "start",
            encoder.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0),
        )?;
        let mut packets = Vec::new();
        if waits {
            let events: IMFMediaEventGenerator = why("its events", encoder.cast())?;
            let mut given = 0;
            loop {
                let event = why(
                    "an event",
                    events.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)),
                )?;
                let kind = why("its kind", event.GetType())? as i32;
                if kind == METransformNeedInput.0 {
                    // Asked for more than there is: the encoder is told to finish once, not waited on.
                    if given < make.pictures {
                        why("input", encoder.ProcessInput(0, &sample(make, given)?, 0))?;
                        given += 1;
                        if given == make.pictures {
                            why("end", encoder.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0))?;
                        }
                    }
                } else if kind == METransformHaveOutput.0 {
                    packets.extend(output(encoder, packets.len())?);
                } else if kind == METransformDrainComplete.0 {
                    break;
                }
            }
        } else {
            for at in 0..make.pictures {
                why("input", encoder.ProcessInput(0, &sample(make, at)?, 0))?;
                while let Some(packet) = output(encoder, packets.len())? {
                    packets.push(packet);
                }
            }
            why("end", encoder.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0))?;
            while let Some(packet) = output(encoder, packets.len())? {
                packets.push(packet);
            }
        }
        if packets.len() == make.pictures {
            Ok(packets)
        } else {
            Err(format!(
                "the encoder gave {} of {}",
                packets.len(),
                make.pictures
            ))
        }
    }
}

const PICTURE_TICKS: i64 = 10_000_000 / RATE as i64;

fn sample(make: &Make, at: usize) -> Result<IMFSample, String> {
    let bytes = picture(make.content, make.width, make.height, at);
    // SAFETY: the buffer is ours and as long as what is copied into it.
    unsafe {
        let sample = why("a sample", MFCreateSample())?;
        let buffer = why("a buffer", MFCreateMemoryBuffer(bytes.len() as u32))?;
        let mut to = core::ptr::null_mut();
        why("lock", buffer.Lock(&mut to, None, None))?;
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), to, bytes.len());
        why("unlock", buffer.Unlock())?;
        why("length", buffer.SetCurrentLength(bytes.len() as u32))?;
        why("add", sample.AddBuffer(&buffer))?;
        why("time", sample.SetSampleTime(at as i64 * PICTURE_TICKS))?;
        why("duration", sample.SetSampleDuration(PICTURE_TICKS))?;
        Ok(sample)
    }
}

fn output(encoder: &IMFTransform, order: usize) -> Result<Option<Packet>, String> {
    // SAFETY: the sample given is ours or none, as the encoder asks; what comes back is taken once.
    unsafe {
        let info = why("output info", encoder.GetOutputStreamInfo(0))?;
        let provides =
            (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
        let given = if info.dwFlags & provides == 0 {
            let sample = why("a sample", MFCreateSample())?;
            let buffer = why("a buffer", MFCreateMemoryBuffer(info.cbSize.max(1 << 20)))?;
            why("add", sample.AddBuffer(&buffer))?;
            Some(sample)
        } else {
            None
        };
        let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(given),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0;
        let answer = encoder.ProcessOutput(0, &mut buffers, &mut status);
        let sample = ManuallyDrop::take(&mut buffers[0].pSample);
        drop(ManuallyDrop::take(&mut buffers[0].pEvents));
        match answer {
            Ok(()) => {}
            Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
            Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                let kind = why("its new type", encoder.GetOutputAvailableType(0, 0))?;
                why("its new type", encoder.SetOutputType(0, &kind, 0))?;
                return Ok(None);
            }
            Err(error) => return Err(format!("output: {error}")),
        }
        let sample = sample.ok_or("an output of nothing")?;
        let buffer = why("one buffer", sample.ConvertToContiguousBuffer())?;
        let mut from = core::ptr::null_mut();
        let mut len = 0;
        why("lock", buffer.Lock(&mut from, None, Some(&mut len)))?;
        let bytes = core::slice::from_raw_parts(from, len as usize).to_vec();
        why("unlock", buffer.Unlock())?;
        let time = why("its time", sample.GetSampleTime())?;
        Ok(Some(Packet {
            bytes,
            start: (time + PICTURE_TICKS / 2) / PICTURE_TICKS,
            order: order as i64,
            begins: sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0,
        }))
    }
}

/// Adds the samples of a row to `out`: bytes, or the high 10 bits of pairs of them.
pub fn samples(row: &[u8], ten_bits: bool, out: &mut Vec<u16>) {
    if ten_bits {
        out.extend(
            row.as_chunks()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair) >> 6),
        );
    } else {
        out.extend(row.iter().map(|sample| u16::from(*sample)));
    }
}
