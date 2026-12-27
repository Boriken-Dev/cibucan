//! Broadcasts made for a test, and what came of converting them read back. Everything is done with FFmpeg's
//! libraries, so no `ffmpeg` program and no file of the repository is needed.

// Each test uses its own part of this.
#![allow(dead_code)]

use core::sync::atomic::{AtomicU32, Ordering};
use std::collections::HashMap;

use ffmpeg_next as ffmpeg;

use ffmpeg::{ChannelLayout, Dictionary, Packet, Rational, codec, encoder, format, frame, media};

/// How long a picture is shown, in ninetieths of a millisecond: thirty pictures a second, less a thousandth.
pub const PICTURE_90K: i64 = 3003;

/// Where a broadcast's clock stands when it begins: ten seconds in.
pub const BEGINS_90K: i64 = 900_000;

/// The size of the pictures made, unless a test asks for another.
pub const WIDTH: u32 = 352;
pub const HEIGHT: u32 = 288;

/// How many bits of a picture's number are written into it.
const BITS: u32 = 10;

/// One access unit of one stream, timed in ninetieths of a millisecond.
#[derive(Clone)]
pub struct Unit {
    pub pid: u16,
    pub pts: i64,
    pub dts: i64,
    pub key: bool,
    pub data: Vec<u8>,
}

/// One stream as a program map lists it.
#[derive(Clone, Copy)]
pub struct Listed {
    pub pid: u16,
    pub stream_type: u8,
    pub language: Option<&'static str>,
}

pub const VIDEO_PID: u16 = 0x100;
pub const SOUND_PID: u16 = 0x101;
pub const SECOND_PID: u16 = 0x102;

pub const MPEG2_TYPE: u8 = 0x02;
pub const H264_TYPE: u8 = 0x1b;
pub const AC3_TYPE: u8 = 0x81;
pub const MP2_TYPE: u8 = 0x04;
pub const DTS_TYPE: u8 = 0x8a;

pub fn listed(pid: u16, stream_type: u8) -> Listed {
    Listed {
        pid,
        stream_type,
        language: None,
    }
}

pub fn named(pid: u16, stream_type: u8, language: &'static str) -> Listed {
    Listed {
        pid,
        stream_type,
        language: Some(language),
    }
}

/// Starts the libraries, which then say nothing but what is fatal.
pub fn started() {
    ffmpeg::init().expect("FFmpeg's libraries start");
    ffmpeg::log::set_level(ffmpeg::log::Level::Fatal);
}

// ---- the pictures ----

/// The luma of picture `number` at `width` by `height`: its number in black and white blocks across the top, and
/// under it a slope with a bar that moves. An interlaced picture has its even lines half a picture later than its
/// odd ones.
pub fn luma(number: i64, width: u32, height: u32, interlaced: bool) -> Vec<u8> {
    let (width, height) = (width as usize, height as usize);
    let mut plane = vec![0u8; width * height];
    for y in 0..height {
        let late = i64::from(interlaced && y % 2 == 0);
        let at = 2 * number + late;
        let bar = (at as usize * 4) % width;
        for x in 0..width {
            plane[y * width + x] = if y < height / 4 {
                let bit = x * BITS as usize / width;
                if number >> bit & 1 == 1 { 235 } else { 16 }
            } else if (x + width - bar) % width < 24 {
                235
            } else {
                (40 + (x * 120 / width) + (y * 40 / height)) as u8
            };
        }
    }
    plane
}

/// The number written into a picture's luma, of any size.
fn number_of(plane: &[u8], width: usize, height: usize, stride: usize) -> i64 {
    let row = height / 8;
    (0..BITS as usize)
        .map(|bit| {
            let middle = (2 * bit + 1) * width / (2 * BITS as usize);
            let sum: u32 = (middle - 2..=middle + 2)
                .map(|x| u32::from(plane[row * stride + x]))
                .sum();
            i64::from(sum / 5 > 128) << bit
        })
        .sum()
}

/// How pictures are to be encoded.
#[derive(Clone, Copy)]
pub struct Pictures {
    /// FFmpeg's name for the encoder.
    pub encoder: &'static str,
    pub width: u32,
    pub height: u32,
    /// The pictures that are made, by number.
    pub from: i64,
    pub to: i64,
    /// How far apart the pictures a decoder can begin at are.
    pub group: u32,
    /// How many pictures shown between two others are sent after both.
    pub between: usize,
    pub interlaced: bool,
    pub under: Under,
}

/// What is under the number of a picture.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Under {
    /// The slope and the bar of [`luma`].
    Slope,
    /// The same, with grain in it that takes bits to keep.
    Grain,
    /// One shade in the even lines and another in the odd ones, which stay apart only while the two fields do.
    Shades,
    /// The same, the two changing places at every picture: a picture made of one of its fields has one shade.
    Swapped,
}

impl Under {
    fn draw(self, plane: &mut [u8], number: i64, width: usize) {
        let height = plane.len() / width;
        for (at, value) in plane.iter_mut().enumerate().skip(height / 4 * width) {
            match self {
                Under::Slope => {}
                Under::Grain => {
                    let mixed =
                        (at as u64 ^ (number as u64) << 32).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                    *value =
                        (i64::from(*value) + (mixed >> 56) as i64 % 41 - 20).clamp(16, 235) as u8;
                }
                Under::Shades | Under::Swapped => {
                    let swapped = self == Under::Swapped && number % 2 == 1;
                    *value = if (at / width).is_multiple_of(2) != swapped {
                        200
                    } else {
                        60
                    }
                }
            }
        }
    }
}

impl Pictures {
    pub fn mpeg2(from: i64, to: i64) -> Pictures {
        Pictures {
            encoder: "mpeg2video",
            width: WIDTH,
            height: HEIGHT,
            from,
            to,
            group: 15,
            between: 2,
            interlaced: false,
            under: Under::Slope,
        }
    }
}

/// The first of the encoders `names` these libraries have.
pub fn encoder_of<'a>(names: &[&'a str]) -> Option<&'a str> {
    started();
    let found = names.iter().copied();
    found
        .into_iter()
        .find(|name| encoder::find_by_name(name).is_some())
}

/// The encoder an input is made with, or a failure that says which is missing.
fn needed(name: &str) -> ffmpeg::Codec {
    encoder::find_by_name(name).unwrap_or_else(|| {
        panic!("these libraries have no `{name}` encoder, which this test makes its input with")
    })
}

/// Picture `n` is shown at [`BEGINS_90K`] plus `n` pictures; what is sent is decoded as many pictures earlier as the
/// encoder needs.
pub fn pictures(asked: Pictures) -> Vec<Unit> {
    encoded_pictures(asked, false).0
}

/// The same, with what a container is to say of them; `apart` for a container that keeps the decoder's setup apart
/// from the pictures.
fn encoded_pictures(asked: Pictures, apart: bool) -> (Vec<Unit>, codec::Parameters) {
    started();
    let codec = needed(asked.encoder);
    let mut context = codec::Context::new_with_codec(codec)
        .encoder()
        .video()
        .expect("an encoder");
    context.set_width(asked.width);
    context.set_height(asked.height);
    context.set_format(format::Pixel::YUV420P);
    context.set_time_base(Rational(1001, 30_000));
    context.set_frame_rate(Some(Rational(30_000, 1001)));
    context.set_bit_rate(3_000_000);
    context.set_gop(asked.group);
    context.set_max_b_frames(asked.between);
    let mut flags = codec::Flags::empty();
    if asked.interlaced {
        flags |= codec::Flags::INTERLACED_DCT | codec::Flags::INTERLACED_ME;
    }
    if apart {
        flags |= codec::Flags::GLOBAL_HEADER;
    }
    context.set_flags(flags);
    let mut options = Dictionary::new();
    if asked.encoder == "libx264" {
        options.set("preset", "veryfast");
        // Open groups: a group's first pictures shown are built on the group before.
        let open = format!(
            "open-gop=1:scenecut=0:b-adapt=0:bframes={}:b-pyramid=none:keyint={}",
            asked.between, asked.group
        );
        options.set("x264-params", &open);
    }
    let mut encoder = context.open_with(options).expect("the encoder opens");
    let mut units = Vec::new();
    let mut drain = |encoder: &mut encoder::Video| {
        let mut packet = Packet::empty();
        while encoder.receive_packet(&mut packet).is_ok() {
            let at = |counted: i64| BEGINS_90K + counted * PICTURE_90K;
            let pts = packet.pts().expect("a time");
            units.push(Unit {
                pid: VIDEO_PID,
                pts: at(pts),
                dts: at(packet.dts().unwrap_or(pts)),
                key: packet.is_key(),
                data: packet.data().expect("bytes").to_vec(),
            });
        }
    };
    for number in asked.from..asked.to {
        let mut made = frame::Video::new(format::Pixel::YUV420P, asked.width, asked.height);
        let mut plane = luma(number, asked.width, asked.height, asked.interlaced);
        asked.under.draw(&mut plane, number, asked.width as usize);
        let stride = made.stride(0);
        for (y, row) in plane.chunks(asked.width as usize).enumerate() {
            made.data_mut(0)[y * stride..y * stride + row.len()].copy_from_slice(row);
        }
        made.data_mut(1).fill(128);
        made.data_mut(2).fill(128);
        made.set_pts(Some(number));
        encoder.send_frame(&made).expect("a picture is taken");
        drain(&mut encoder);
    }
    encoder.send_eof().expect("the pictures end");
    drain(&mut encoder);
    let parameters = codec::Parameters::from(&encoder);
    (units, parameters)
}

// ---- the sound ----

/// A tone as `name` (`ac3`, `mp2` or `dca`) encodes it, stereo at 48 kHz, from `from` to `to` pictures of the
/// broadcast's clock.
pub fn sound(name: &str, pid: u16, from: i64, to: i64) -> Vec<Unit> {
    encoded_sound(name, pid, from, to).0
}

fn encoded_sound(name: &str, pid: u16, from: i64, to: i64) -> (Vec<Unit>, codec::Parameters) {
    started();
    let codec = needed(name);
    let mut context = codec::Context::new_with_codec(codec)
        .encoder()
        .audio()
        .expect("an encoder");
    let sample = match name {
        "mp2" => format::Sample::I16(format::sample::Type::Packed),
        "dca" => format::Sample::I32(format::sample::Type::Packed),
        _ => format::Sample::F32(format::sample::Type::Planar),
    };
    context.set_rate(48_000);
    context.set_channel_layout(ChannelLayout::STEREO);
    context.set_format(sample);
    context.set_bit_rate(if name == "dca" { 768_000 } else { 128_000 });
    // FFmpeg's DTS encoder is one it calls experimental.
    context.compliance(codec::Compliance::Experimental);
    context.set_time_base(Rational(1, 48_000));
    let mut encoder = context.open_as(codec).expect("the encoder opens");
    let samples = encoder.frame_size() as usize;
    // Samples are counted on the pictures' clock: 48000 to 90000.
    let begins = (BEGINS_90K + from * PICTURE_90K) * 8 / 15;
    let ends = (BEGINS_90K + to * PICTURE_90K) * 8 / 15;
    let mut units = Vec::new();
    let mut drain = |encoder: &mut encoder::Audio| {
        let mut packet = Packet::empty();
        while encoder.receive_packet(&mut packet).is_ok() {
            let pts = packet.pts().expect("a time") * 15 / 8;
            let data = packet.data().expect("bytes").to_vec();
            units.push(Unit {
                pid,
                pts,
                dts: pts,
                key: true,
                data,
            });
        }
    };
    let mut at = begins;
    while at < ends {
        let mut made = frame::Audio::new(sample, samples, ChannelLayout::STEREO);
        made.set_rate(48_000);
        made.set_pts(Some(at));
        let tone = |n: usize| {
            ((at as usize + n) as f32 * 440.0 * core::f32::consts::TAU / 48_000.0).sin() * 0.4
        };
        if name == "mp2" {
            for (n, pair) in made.data_mut(0).chunks_mut(4).take(samples).enumerate() {
                let value = ((tone(n) * 32_767.0) as i16).to_le_bytes();
                pair.copy_from_slice(&[value[0], value[1], value[0], value[1]]);
            }
        } else if name == "dca" {
            for (n, pair) in made.data_mut(0).chunks_mut(8).take(samples).enumerate() {
                let value = ((tone(n) * 2_147_000_000.0) as i32).to_le_bytes();
                pair[..4].copy_from_slice(&value);
                pair[4..].copy_from_slice(&value);
            }
        } else {
            for channel in 0..2 {
                for (n, value) in made.plane_mut::<f32>(channel).iter_mut().enumerate() {
                    *value = tone(n);
                }
            }
        }
        encoder.send_frame(&made).expect("sound is taken");
        drain(&mut encoder);
        at += samples as i64;
    }
    encoder.send_eof().expect("the sound ends");
    drain(&mut encoder);
    units.retain(|unit| unit.pts >= BEGINS_90K + from * PICTURE_90K);
    let parameters = codec::Parameters::from(&encoder);
    (units, parameters)
}

// ---- the transport stream ----

fn crc(bytes: &[u8]) -> u32 {
    bytes.iter().fold(u32::MAX, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte) << 24, |crc, _| {
            (crc << 1)
                ^ if crc & 0x8000_0000 != 0 {
                    0x04c1_1db7
                } else {
                    0
                }
        })
    })
}

/// A table's section: its number, the version, and what it holds.
fn section(table: u8, of: u16, version: u8, body: &[u8]) -> Vec<u8> {
    let length = body.len() + 9;
    let mut section = vec![
        table,
        0xb0 | (length >> 8) as u8,
        length as u8,
        (of >> 8) as u8,
        of as u8,
        0xc1 | (version & 0x1f) << 1,
        0,
        0,
    ];
    section.extend_from_slice(body);
    let check = crc(&section);
    section.extend_from_slice(&check.to_be_bytes());
    section
}

struct Muxer {
    out: Vec<u8>,
    /// How many packets of each stream there have been.
    counted: HashMap<u16, u8>,
}

impl Muxer {
    /// One packet of `pid` with as much of `payload` as it holds, and a clock reference when there is one. Answers
    /// how much it took.
    fn packet(&mut self, pid: u16, starts: bool, payload: &[u8], clock: Option<i64>) -> usize {
        let count = self.counted.entry(pid).or_insert(0);
        let mut adaptation = Vec::new();
        if let Some(clock) = clock {
            let base = clock as u64;
            adaptation.push(0x10);
            adaptation.extend([
                (base >> 25) as u8,
                (base >> 17) as u8,
                (base >> 9) as u8,
                (base >> 1) as u8,
                ((base & 1) << 7) as u8 | 0x7e,
                0,
            ]);
        }
        let room = 184
            - if adaptation.is_empty() {
                0
            } else {
                adaptation.len() + 1
            };
        let taken = payload.len().min(room);
        let stuffing = room - taken;
        let has_field = !adaptation.is_empty() || stuffing > 0;
        self.out.extend([
            0x47,
            (pid >> 8) as u8 | if starts { 0x40 } else { 0 },
            pid as u8,
            if has_field { 0x30 } else { 0x10 } | *count,
        ]);
        *count = (*count + 1) % 16;
        if has_field {
            let mut length = 183 - taken;
            self.out.push(length as u8);
            if length > 0 {
                if adaptation.is_empty() {
                    adaptation.push(0);
                }
                length -= adaptation.len();
                self.out.extend(&adaptation);
                self.out.extend(core::iter::repeat_n(0xff, length));
            }
        }
        self.out.extend_from_slice(&payload[..taken]);
        taken
    }

    fn table(&mut self, pid: u16, section: &[u8]) {
        let mut payload = vec![0];
        payload.extend_from_slice(section);
        let mut at = 0;
        while at < payload.len() {
            at += self.packet(pid, at == 0, &payload[at..], None);
        }
    }

    fn tables(&mut self, version: u8, streams: &[Listed]) {
        self.table(0, &section(0, 1, 0, &[0, 1, 0xf0, 0x00]));
        let mut map = vec![0xe0 | (VIDEO_PID >> 8) as u8, VIDEO_PID as u8, 0xf0, 0];
        for stream in streams {
            let mut described = Vec::new();
            if let Some(language) = stream.language {
                described.extend([0x0a, 4]);
                described.extend(language.as_bytes());
                described.push(0);
            }
            if stream.stream_type == AC3_TYPE {
                described.extend([0x05, 4]);
                described.extend(b"AC-3");
            }
            map.extend([
                stream.stream_type,
                0xe0 | (stream.pid >> 8) as u8,
                stream.pid as u8,
                0xf0,
                described.len() as u8,
            ]);
            map.extend(described);
        }
        self.table(0x1000, &section(2, 1, version, &map));
    }

    fn unit(&mut self, unit: &Unit, stream: Listed) {
        let video = unit.pid == VIDEO_PID;
        let id = match stream.stream_type {
            _ if video => 0xe0,
            AC3_TYPE | DTS_TYPE => 0xbd,
            _ => 0xc0,
        };
        let stamp = |mark: u8, at: i64| {
            let at = at as u64;
            [
                mark << 4 | ((at >> 29) as u8 & 0x0e) | 1,
                (at >> 22) as u8,
                ((at >> 14) as u8 & 0xfe) | 1,
                (at >> 7) as u8,
                ((at << 1) as u8 & 0xfe) | 1,
            ]
        };
        let mut header = vec![0x80];
        if unit.dts == unit.pts {
            header.extend([0x80, 5]);
            header.extend(stamp(2, unit.pts));
        } else {
            header.extend([0xc0, 10]);
            header.extend(stamp(3, unit.pts));
            header.extend(stamp(1, unit.dts));
        }
        let length = header.len() + unit.data.len();
        let length = if video || length > 0xffff { 0 } else { length };
        let mut pes = vec![0, 0, 1, id, (length >> 8) as u8, length as u8];
        pes.extend(header);
        pes.extend_from_slice(&unit.data);
        let mut at = 0;
        while at < pes.len() {
            let clock = (at == 0 && video).then(|| unit.dts - 45_000);
            at += self.packet(unit.pid, at == 0, &pes[at..], clock);
        }
    }
}

/// The transport stream of `units`, whose program map lists, from each time on, the streams that `maps` says. A unit
/// of a stream the map does not then list is left out.
pub fn transport(maps: &[(i64, Vec<Listed>)], units: &[Unit]) -> Vec<u8> {
    transport_moved(maps, units, |_| 0)
}

/// The same, each unit stamped as many ticks later than its own time as `moved` says, in the 33 bits a stamp has:
/// they are sent in the order of their own times, so that a clock may jump between two of them.
pub fn transport_moved(
    maps: &[(i64, Vec<Listed>)],
    units: &[Unit],
    moved: impl Fn(&Unit) -> i64,
) -> Vec<u8> {
    let mut units = units.to_vec();
    units.sort_by_key(|unit| unit.dts);
    let mut muxer = Muxer {
        out: Vec::new(),
        counted: HashMap::new(),
    };
    let mut at = 0;
    let mut tabled = i64::MIN;
    for unit in &units {
        let mut changed = false;
        while at + 1 < maps.len() && unit.dts >= maps[at + 1].0 {
            at += 1;
            changed = true;
        }
        let streams = &maps[at].1;
        // A table every tenth of a second, and at once when it changes.
        if changed || unit.dts >= tabled.saturating_add(9_000) {
            muxer.tables(at as u8, streams);
            tabled = unit.dts;
        }
        if let Some(stream) = streams.iter().find(|stream| stream.pid == unit.pid) {
            let by = moved(unit);
            let stamped = Unit {
                pts: unit.pts + by,
                dts: unit.dts + by,
                ..unit.clone()
            };
            muxer.unit(&stamped, *stream);
        }
    }
    muxer.out
}

// ---- what came of it ----

/// A picture that was decoded from a result.
#[derive(Debug, Clone)]
pub struct Seen {
    /// When it is shown, in milliseconds.
    pub at_ms: f64,
    /// The number written into it.
    pub number: i64,
    pub width: u32,
    pub height: u32,
    pub interlaced: bool,
    pub top_first: bool,
    /// How far its luma is from the picture of its number, on average.
    pub off: f64,
    /// How much its neighbouring lines differ under the number: the two fields of a picture apart have them differ
    /// where the bar moved.
    pub combed: f64,
}

/// One stream of a result.
#[derive(Debug)]
pub struct Track {
    pub codec: String,
    pub language: Option<String>,
    /// When each of its frames is shown, in milliseconds, in the order they are sent.
    pub times_ms: Vec<f64>,
}

/// A result read back.
#[derive(Debug)]
pub struct Read {
    pub video: Option<Track>,
    pub sounds: Vec<Track>,
    pub seen: Vec<Seen>,
}

/// A file of a test's own, gone when dropped.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn holding(bytes: &[u8]) -> Scratch {
        static MADE: AtomicU32 = AtomicU32::new(0);
        let number = MADE.fetch_add(1, Ordering::Relaxed);
        let name = format!("cibucan-live-{}-{number}", std::process::id());
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, bytes).expect("a file of the test's own");
        Scratch(path)
    }

    fn path(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Reads a result with FFmpeg's own reader, and decodes its picture; or says why it has no picture and sound to
/// read.
pub fn read(bytes: &[u8]) -> Result<Read, String> {
    started();
    let file = Scratch::holding(bytes);
    let mut input = format::input(&file.path())
        .map_err(|why| format!("{} bytes that cannot be read: {why}", bytes.len()))?;
    let mut video = None;
    let mut sounds = Vec::new();
    let mut tracks = Vec::new();
    let mut decoder = None;
    for stream in input.streams() {
        let base = f64::from(stream.time_base()) * 1000.0;
        let track = Track {
            codec: stream.parameters().id().name().to_string(),
            language: stream.metadata().get("language").map(str::to_string),
            times_ms: Vec::new(),
        };
        let kind = stream.parameters().medium();
        if kind == media::Type::Video && video.is_none() {
            let context = codec::Context::from_parameters(stream.parameters()).expect("parameters");
            decoder = Some(context.decoder().video().expect("a decoder"));
            video = Some(track);
            tracks.push((base, None));
        } else {
            sounds.push(track);
            tracks.push((base, Some(sounds.len() - 1)));
        }
    }
    let mut seen = Vec::new();
    let mut take = |decoder: &mut ffmpeg::decoder::Video, base: f64| {
        let mut made = frame::Video::empty();
        while decoder.receive_frame(&mut made).is_ok() {
            let (width, height) = (made.width() as usize, made.height() as usize);
            let (plane, stride) = (made.data(0), made.stride(0));
            let number = number_of(plane, width, height, stride);
            let wanted = luma(number, made.width(), made.height(), false);
            let under = height / 4 + 4..height;
            let mut off = 0u64;
            let mut combed = 0u64;
            for y in under.clone() {
                for x in 0..width {
                    off += u64::from(plane[y * stride + x].abs_diff(wanted[y * width + x]));
                    if y + 1 < height {
                        let next = plane[(y + 1) * stride + x];
                        combed += u64::from(plane[y * stride + x].abs_diff(next));
                    }
                }
            }
            let counted = (under.len() * width) as f64;
            seen.push(Seen {
                at_ms: made.timestamp().map_or(f64::NAN, |at| at as f64 * base),
                number,
                width: made.width(),
                height: made.height(),
                interlaced: made.is_interlaced(),
                top_first: made.is_top_first(),
                off: off as f64 / counted,
                combed: combed as f64 / counted,
            });
        }
    };
    let mut picture_base = 0.0;
    loop {
        let mut packet = Packet::empty();
        match packet.read(&mut input) {
            Ok(()) => {}
            Err(ffmpeg::Error::Eof) => break,
            Err(_) => continue,
        }
        let Some(&(base, sound)) = tracks.get(packet.stream()) else {
            continue;
        };
        let at = packet.pts().map_or(f64::NAN, |at| at as f64 * base);
        match sound {
            Some(sound) => sounds[sound].times_ms.push(at),
            None => {
                picture_base = base;
                video.as_mut().expect("a picture").times_ms.push(at);
                let decoder = decoder.as_mut().expect("a decoder");
                let _ = decoder.send_packet(&packet);
                take(decoder, base);
            }
        }
    }
    if let Some(decoder) = decoder.as_mut() {
        let _ = decoder.send_eof();
        take(decoder, picture_base);
    }
    if video.is_none() || seen.is_empty() || sounds.iter().all(|one| one.times_ms.is_empty()) {
        return Err(format!(
            "{} bytes with {} pictures and {} sounds",
            bytes.len(),
            seen.len(),
            sounds.len()
        ));
    }
    Ok(Read {
        video,
        sounds,
        seen,
    })
}

/// How coarsely each slice of the MPEG-2 picture in a result is quantized: the code its header begins with.
pub fn coarseness(bytes: &[u8]) -> Vec<u8> {
    started();
    let file = Scratch::holding(bytes);
    let mut input = format::input(&file.path()).expect("a result to read");
    let picture = input.streams().best(media::Type::Video).expect("a picture");
    let picture = picture.index();
    let mut codes = Vec::new();
    for (stream, packet) in input.packets() {
        if stream.index() != picture {
            continue;
        }
        let data = packet.data().unwrap_or_default();
        codes.extend(
            data.windows(5)
                .filter(|at| at[..3] == [0, 0, 1] && (1..=0xaf).contains(&at[3]))
                .map(|at| at[4] >> 3),
        );
    }
    codes
}

/// A picture's caption pairs, and when it is shown, in milliseconds.
pub type Carried = (f64, Vec<[u8; 3]>);

/// The ATSC A/53 caption pairs each picture of a result carries, as its stream has them: of pairs with no zero in
/// them, which H.264 writes as they are.
pub fn carried(bytes: &[u8]) -> Vec<Carried> {
    started();
    let file = Scratch::holding(bytes);
    let mut input = format::input(&file.path()).expect("a result to read");
    let picture = input.streams().best(media::Type::Video).expect("a picture");
    let (picture, base) = (picture.index(), f64::from(picture.time_base()) * 1000.0);
    let mut carried = Vec::new();
    for (stream, packet) in input.packets() {
        if stream.index() != picture {
            continue;
        }
        let data = packet.data().unwrap_or_default();
        let Some(at) = data.windows(5).position(|found| found == b"GA94\x03") else {
            continue;
        };
        let count = usize::from(data[at + 5] & 0x1f);
        let pairs = data[at + 7..].as_chunks::<3>().0;
        let when = packet.pts().expect("a time") as f64 * base;
        carried.push((when, pairs[..count].to_vec()));
    }
    carried
}

/// The longest there is between one time and the next, in order of time.
pub fn longest_gap(times_ms: &[f64]) -> f64 {
    let mut times = times_ms.to_vec();
    times.sort_by(f64::total_cmp);
    times
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .fold(0.0, f64::max)
}

// ---- an MP4 written otherwise than a conversion writes one ----

/// An MP4 and when the sound in it begins, on the broadcast's clock.
pub struct Mp4 {
    pub bytes: Vec<u8>,
    pub heard: i64,
}

/// Fragmented MP4 whose pictures are sent out of the order they are shown in, with offsets below zero (`trun`
/// version 1), and MP2 sound.
pub fn mp4_with_negative_offsets(asked: Pictures) -> Mp4 {
    let (video, picture_is) = encoded_pictures(asked, true);
    let (audio, sound_is) = encoded_sound("mp2", SOUND_PID, asked.from, asked.to);
    let heard = audio[0].pts;
    let file = Scratch::holding(&[]);
    let mut output = format::output_as(&file.path(), "mp4").expect("a file");
    for parameters in [picture_is, sound_is] {
        output
            .add_stream(encoder::find(codec::Id::None))
            .expect("a stream")
            .set_parameters(parameters);
    }
    let mut options = Dictionary::new();
    // `frag_discont` keeps each stream's first time where it is put.
    let flags = "frag_keyframe+empty_moov+default_base_moof+frag_discont+negative_cts_offsets";
    options.set("movflags", flags);
    output.write_header_with(options).expect("begun");
    let bases: Vec<Rational> = output.streams().map(|stream| stream.time_base()).collect();
    let mut units: Vec<(usize, &Unit)> = video.iter().map(|unit| (0, unit)).collect();
    units.extend(audio.iter().map(|unit| (1, unit)));
    units.sort_by_key(|(_, unit)| unit.dts);
    for (stream, unit) in units {
        let mut packet = Packet::copy(&unit.data);
        packet.set_stream(stream);
        // A tenth of a second in, so that nothing is decoded before zero.
        packet.set_pts(Some(unit.pts - BEGINS_90K + 9_000));
        packet.set_dts(Some(unit.dts - BEGINS_90K + 9_000));
        if unit.key {
            packet.set_flags(ffmpeg::codec::packet::Flags::KEY);
        }
        packet.rescale_ts(Rational(1, 90_000), bases[stream]);
        packet.write_interleaved(&mut output).expect("written");
    }
    output.write_trailer().ok();
    drop(output);
    Mp4 {
        bytes: std::fs::read(&file.0).expect("what was written"),
        heard,
    }
}
