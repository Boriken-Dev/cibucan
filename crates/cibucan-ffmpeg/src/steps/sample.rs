//! Streams made by the libraries themselves, for proofs and benches: nothing binary is kept, every input is made
//! where it is used, with the encoders this build has. [`probe`] reads one back: each track's count and times.

use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;

use cibucan::guatiao::{Bytes, Map};
use cibucan::unit::{Unit, unit_of_vec};
use cibucan_media::formats::medium;
use cibucan_media::forms::{
    PacketDescription, PictureDescription, PixelAspect, SoundDescription, TimeBase, layout,
};
use ffmpeg::{format, frame};
use ffmpeg_next as ffmpeg;

use super::Library;
use super::colour::Colour;
use super::parts::{Asked, Decode, Encode, Join, Part, Split};
use crate::raw;
use crate::raw::subtitles::{Bitmap, Encoder, Rect};

/// What to make.
#[derive(Debug, Clone)]
pub struct Sample {
    /// The container's type: `video/mp2t`, `video/mp4`, `video/x-matroska`, `audio/mp4`.
    pub container: String,
    /// The picture's width.
    pub width: u32,
    /// Its height.
    pub height: u32,
    /// Pictures a second.
    pub rate: u32,
    /// How many pictures; without a picture track, how long the sound is, in pictures' time.
    pub pictures: u32,
    /// Whether it has a picture track; else sound alone.
    pub picture: bool,
    /// Busy: every picture new noise, the hardest to encode; else a still scene with a little movement.
    pub busy: bool,
    /// Pictures coded as two fields, top first (what MPEG-2 of a broadcast is).
    pub interlaced: bool,
    /// Pictures of 10 bits (`yuv420p10le`), for an encoder that takes them.
    pub ten_bit: bool,
    /// Pictures at uneven times: after every fourth, a gap of one picture's time.
    pub variable_rate: bool,
    /// B pictures in a row the encoder may make; its own choice when `None`.
    pub b_frames: Option<u32>,
    /// Whether it has a sound track as well.
    pub sound: bool,
    /// The sound's encoder, by the libraries' name: `aac`, `ac3`.
    pub sound_encoder: String,
    /// The sound's channels, on their usual speakers: 2, or 6 for 5.1.
    pub channels: u32,
    /// How many sound tracks, each the same sound.
    pub sound_tracks: u32,
    /// A track of subtitles (SubRip), a line a second.
    pub subtitles: bool,
    /// The encoder, by the libraries' name; else the first that encodes H.264 here.
    pub encoder: Option<String>,
    /// Bits a second of the picture.
    pub bit_rate: Option<u64>,
    /// Seconds of sound before the first picture: one track far ahead of the other.
    pub sound_lead: u32,
    /// The shape of a pixel, its width to its height, when it is not square.
    pub pixel_aspect: Option<(u32, u32)>,
    /// How far the container says to turn the pictures when they are shown, in degrees clockwise.
    pub rotation: Option<u32>,
    /// The size of the second half of the pictures: one track whose size changes in the stream, which a transport
    /// stream carries.
    pub then: Option<(u32, u32)>,
}

impl Sample {
    /// A sample of `container` at this size: 25 a second, two seconds, still, with stereo AAC.
    pub fn new(container: &str, width: u32, height: u32) -> Sample {
        Sample {
            container: container.to_string(),
            width,
            height,
            rate: 25,
            pictures: 50,
            picture: true,
            busy: false,
            interlaced: false,
            ten_bit: false,
            variable_rate: false,
            b_frames: None,
            sound: true,
            sound_encoder: "aac".to_string(),
            channels: 2,
            sound_tracks: 1,
            subtitles: false,
            encoder: None,
            bit_rate: None,
            sound_lead: 0,
            pixel_aspect: None,
            rotation: None,
            then: None,
        }
    }

    /// The time of the `at`-th picture, in pictures' time.
    fn time_of(&self, at: i64) -> i64 {
        if self.variable_rate { at + at / 4 } else { at }
    }
}

/// A picture of `width` by `height`, the `at`-th of a sample, placed at `time`.
fn picture(sample: &Sample, at: i64, time: i64, seed: &mut u64) -> Option<Unit> {
    let (width, height) = (sample.width, sample.height);
    let pixel = if sample.ten_bit {
        format::Pixel::YUV420P10LE
    } else {
        format::Pixel::YUV420P
    };
    let size = if sample.ten_bit { 2 } else { 1 };
    let mut made = frame::Video::new(pixel, width, height);
    for plane in 0..3 {
        let stride = made.stride(plane);
        let (columns, rows) = if plane == 0 {
            (width as usize, height as usize)
        } else {
            (width.div_ceil(2) as usize, height.div_ceil(2) as usize)
        };
        let data = made.data_mut(plane);
        for y in 0..rows {
            let row = &mut data[y * stride..y * stride + columns * size];
            for x in 0..columns {
                let value: u16 = if sample.busy {
                    // A cheap generator: what matters is that no two pictures, or places, are alike.
                    *seed ^= *seed << 13;
                    *seed ^= *seed >> 7;
                    *seed ^= *seed << 17;
                    (*seed >> 24) as u16
                } else if plane == 0 {
                    ((x + y) as i64 + at * 2) as u16 & 0xFF
                } else {
                    128
                };
                if sample.ten_bit {
                    row[x * 2..x * 2 + 2].copy_from_slice(&((value & 0xFF) << 2).to_le_bytes());
                } else {
                    row[x] = value as u8;
                }
            }
        }
    }
    made.set_pts(Some(time));
    if sample.interlaced {
        raw::set_interlaced(&mut made);
    }
    raw::picture_unit(&mut made)
}

/// Whether sound of `channels` is made planar: a unit holds at most four planes, so more is interleaved.
fn planar(channels: u32) -> bool {
    channels <= 4
}

/// A block of 1000 samples at 48 kHz on `channels` channels, the `at`-th: 32-bit floats, a tone on each; planar
/// up to four channels, else interleaved.
fn sound_block(at: i64, channels: u32) -> Option<Unit> {
    let kind = if planar(channels) {
        format::sample::Type::Planar
    } else {
        format::sample::Type::Packed
    };
    let mut sound = frame::Audio::new(
        format::Sample::F32(kind),
        1000,
        ffmpeg::ChannelLayout::default(i32::try_from(channels).unwrap_or(2)),
    );
    sound.set_rate(48_000);
    let tone = |channel: usize, n: usize| {
        let pitch = 0.05 + channel as f32 * 0.01;
        ((at as usize * 1000 + n) as f32 * pitch).sin() * 0.2
    };
    if planar(channels) {
        for channel in 0..channels as usize {
            let samples: &mut [f32] = sound.plane_mut(channel);
            for (n, sample) in samples.iter_mut().enumerate() {
                *sample = tone(channel, n);
            }
        }
    } else {
        let channels = channels as usize;
        let data = sound.data_mut(0);
        for n in 0..1000 {
            for channel in 0..channels {
                let at = (n * channels + channel) * 4;
                data[at..at + 4].copy_from_slice(&tone(channel, n).to_le_bytes());
            }
        }
    }
    sound.set_pts(Some(at * 1000));
    raw::sound_unit(&mut sound)
}

fn sound_description(channels: u32) -> Map {
    SoundDescription {
        sample_rate: 48_000,
        channels,
        bytes: 4,
        planar: planar(channels),
        format: Some("f32".to_string()),
        time_base: Some(TimeBase::of(1, 48_000)),
        ..SoundDescription::default()
    }
    .to_map()
}

/// Puts `unit` in `part`'s input `input`, handing what it gives to `out` until it takes it.
fn put(
    part: &mut dyn Part,
    input: u32,
    unit: Unit,
    out: &mut dyn FnMut(Unit),
) -> Result<(), String> {
    let mut unit = Some(unit);
    let mut tries = 0;
    while let Some(held) = unit.take() {
        unit = part
            .put(input, held)
            .map_err(|why| why.message().to_string())?;
        while let Some(made) = part.take(0).map_err(|why| why.message().to_string())? {
            out(made);
        }
        if unit.is_some() {
            tries += 1;
            if tries > 100_000 {
                return Err("it stopped taking".to_string());
            }
            std::thread::yield_now();
        }
    }
    Ok(())
}

/// Ends `part`'s inputs and hands the rest to `out`.
fn finish(part: &mut dyn Part, inputs: u32, out: &mut dyn FnMut(Unit)) -> Result<(), String> {
    for input in 0..inputs {
        part.end(input).map_err(|why| why.message().to_string())?;
    }
    let mut rounds = 0;
    while !part.ended(0) {
        match part.take(0).map_err(|why| why.message().to_string())? {
            Some(made) => out(made),
            None => {
                rounds += 1;
                if rounds > 1_000_000 {
                    return Err("it never ended".to_string());
                }
                std::thread::yield_now();
            }
        }
    }
    Ok(())
}

/// Seconds of `at` on `time_base`.
fn seconds(at: i64, time_base: TimeBase) -> f64 {
    at as f64 * f64::from(time_base.num) / f64::from(time_base.den.max(1))
}

/// Makes `sample` with the encoders `library` found.
///
/// # Errors
///
/// No encoder of H.264 here (or the one named), an encoder that refuses what is asked (10 bits, a speaker
/// layout), said in words; or the libraries failed.
pub fn make(library: &Library, sample: &Sample) -> Result<Vec<u8>, String> {
    make_with(library, sample, Vec::new())
}

/// A picture of a subtitle to draw.
#[derive(Debug, Clone, Default)]
pub struct Drawn {
    /// Its left edge on the canvas.
    pub x: u32,
    /// Its top edge.
    pub y: u32,
    /// Its width.
    pub width: u32,
    /// Its height.
    pub height: u32,
    /// Its colours as red, green, blue and alpha, 256 at most.
    pub colours: Vec<[u8; 4]>,
    /// A colour a pixel, row after row.
    pub indices: Vec<u8>,
    /// Shown also when no subtitles were asked for.
    pub forced: bool,
}

/// One event of a subtitle track to make.
#[derive(Debug, Clone, Default)]
pub struct Cue {
    /// When it begins, in milliseconds.
    pub at_ms: i64,
    /// How long it shows.
    pub for_ms: u32,
    /// Its words, as the text of an ASS event (`{\i1}`, `\N`); of a track of text.
    pub text: String,
    /// Its pictures; of a track of pictures.
    pub drawn: Vec<Drawn>,
}

/// A subtitle track: what its packets are, and each.
#[derive(Debug)]
pub struct CueTrack {
    /// The track, in milliseconds.
    pub description: PacketDescription,
    /// Its packets.
    pub packets: Vec<Unit>,
}

/// The header of an ASS script, which the encoders of text are told.
const SCRIPT: &str = "[Script Info]\r\nScriptType: v4.00+\r\nPlayResX: 384\r\nPlayResY: 288\r\n\r\n\
    [V4+ Styles]\r\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, \
    Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, \
    MarginL, MarginR, MarginV, Encoding\r\nStyle: Default,Arial,16,&Hffffff,&Hffffff,&H0,&H0,0,0,0,0,100,100,0,0,\
    1,1,0,2,10,10,10,1\r\n\r\n[Events]\r\n\
    Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\r\n";

/// A track of `codec` (`subrip`, `ass`, `ssa`, `mov_text`, `webvtt`, `dvd_subtitle`, `dvb_subtitle`) made of
/// `cues` by the libraries' encoder, for a canvas of `canvas` where it is of pictures.
///
/// # Errors
///
/// A build without the encoder, or a cue it refuses, in words.
pub fn cue_track(codec: &str, canvas: (u32, u32), cues: &[Cue]) -> Result<CueTrack, String> {
    let name = match codec {
        "subrip" => "srt",
        "dvd_subtitle" => "dvdsub",
        "dvb_subtitle" => "dvbsub",
        other => other,
    };
    let mut encoder = Encoder::open(name, canvas, SCRIPT)?;
    let mut packets = Vec::new();
    for (order, cue) in cues.iter().enumerate() {
        let mut rects: Vec<Rect> = cue.drawn.iter().map(drawn).collect();
        if !cue.text.is_empty() {
            rects.push(Rect::Event(format!(
                "{order},0,Default,,0,0,0,,{}",
                cue.text
            )));
        }
        let mut unit = unit_of_vec(encoder.encode(&rects, cue.for_ms)?);
        unit.set_place(cue.at_ms, u64::from(cue.for_ms));
        unit.set_order(cue.at_ms);
        unit.set_flags(unit.flags() | cibucan::unit::flags::BEGINS);
        packets.push(unit);
    }
    let setup = encoder.setup();
    Ok(CueTrack {
        description: PacketDescription {
            codec: codec.to_string(),
            medium: "text".to_string(),
            time_base: TimeBase::of(1, 1000),
            setup: (!setup.is_empty()).then(|| Bytes::from(setup)),
            ..PacketDescription::default()
        },
        packets,
    })
}

fn drawn(picture: &Drawn) -> Rect {
    Rect::Picture(Bitmap {
        x: i32::try_from(picture.x).unwrap_or(0),
        y: i32::try_from(picture.y).unwrap_or(0),
        width: picture.width,
        height: picture.height,
        forced: picture.forced,
        colours: picture
            .colours
            .iter()
            .map(|&[red, green, blue, alpha]| u32::from_be_bytes([alpha, red, green, blue]))
            .collect(),
        indices: picture.indices.clone(),
    })
}

/// As [`make`], with the subtitle tracks `more` after its own.
///
/// # Errors
///
/// As [`make`].
pub fn make_with(
    library: &Library,
    sample: &Sample,
    more: Vec<CueTrack>,
) -> Result<Vec<u8>, String> {
    let found = library.found()?;
    let _doing = super::watch::doing(|| format!("making a sample {}", sample.container));
    let global_header = !sample.container.ends_with("mp2t");
    let asked = Asked {
        bit_rate: sample.bit_rate,
        global_header,
        keyframe_ms: 2000,
        b_frames: sample.b_frames,
        colour: Colour::default(),
        keyframes: None,
        rate_from_times: false,
        preset: None,
        low_latency: false,
        to_quality: false,
        language: None,
        one_sound: false,
    };
    let lead = i64::from(sample.sound_lead) * i64::from(sample.rate);
    let mut tracks: Vec<(Map, Vec<Unit>)> = Vec::new();

    if sample.picture {
        let encoder = match &sample.encoder {
            Some(name) => name.clone(),
            None => found
                .encoders
                .iter()
                .filter(|proven| proven.picture && proven.codec == "h264")
                .min_by_key(|proven| proven.hardware)
                .map(|proven| proven.name.clone())
                .ok_or("no encoder of H.264 here")?,
        };
        let description = |sample: &Sample| PictureDescription {
            width: sample.width,
            height: sample.height,
            layout: if sample.ten_bit {
                layout::YUV420P10
            } else {
                layout::YUV420P
            }
            .to_string(),
            frame_rate: Some(sample.rate * 1000),
            interlaced: Some(sample.interlaced),
            surface: None,
            time_base: Some(TimeBase::of(1, sample.rate)),
            detail: None,
            pixel_aspect: sample
                .pixel_aspect
                .map(|(width, height)| PixelAspect { width, height }),
            rotation: sample.rotation,
            ..PictureDescription::default()
        };
        // One encoder for each size there is.
        let half = sample.then.map_or(sample.pictures, |_| sample.pictures / 2);
        let mut sizes = alloc::vec![(sample.clone(), 0..half)];
        if let Some((width, height)) = sample.then {
            let second = Sample {
                width,
                height,
                ..sample.clone()
            };
            sizes.push((second, half..sample.pictures));
        }
        let mut packets = Vec::new();
        let mut described = None;
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        for (sample, pictures_of) in sizes {
            let mut pictures = Encode::new(&encoder, true, asked.clone());
            pictures
                .described(0, &description(&sample).to_map())
                .map_err(|why| why.message().to_string())?;
            for at in pictures_of.map(i64::from) {
                let made = picture(&sample, at, sample.time_of(at), &mut seed)
                    .ok_or("a picture does not fit a unit")?;
                put(&mut pictures, 0, made, &mut |packet| packets.push(packet))?;
            }
            finish(&mut pictures, 1, &mut |packet| packets.push(packet))?;
            described = described.or_else(|| pictures.describe(0));
        }
        // The pictures begin after the sound's lead, on their own clock (`1/rate`).
        for packet in &mut packets {
            let (start, order, length) = (packet.start(), packet.order(), packet.length());
            packet.set_place(start + lead, length);
            packet.set_order(order + lead);
        }
        let described = described.ok_or("the pictures were not described")?;
        if sample.ten_bit {
            let made = PacketDescription::of(&described).ok_or("not packets")?;
            if made
                .layout
                .as_deref()
                .is_some_and(|layout| !layout.contains("10"))
            {
                return Err(format!(
                    "`{encoder}` made {:?} of 10-bit pictures",
                    made.layout
                ));
            }
        }
        tracks.push((described, packets));
    }

    if sample.sound {
        let last = sample.time_of(i64::from(sample.pictures));
        let blocks = (last + lead) * 48 / i64::from(sample.rate);
        for _ in 0..sample.sound_tracks.max(1) {
            let mut sound = Encode::new(&sample.sound_encoder, false, asked.clone());
            sound
                .described(0, &sound_description(sample.channels))
                .map_err(|why| why.message().to_string())?;
            let mut packets = Vec::new();
            for at in 0..blocks {
                let block = sound_block(at, sample.channels)
                    .ok_or("a block of sound does not fit a unit")?;
                put(&mut sound, 0, block, &mut |packet| packets.push(packet))?;
            }
            finish(&mut sound, 1, &mut |packet| packets.push(packet))?;
            tracks.push((
                sound.describe(0).ok_or("the sound was not described")?,
                packets,
            ));
        }
    }

    if sample.subtitles {
        let last = sample.time_of(i64::from(sample.pictures)) + lead;
        let lines = last / i64::from(sample.rate);
        let mut packets = Vec::new();
        for line in 0..lines {
            let mut unit = unit_of_vec(format!("line {}", line + 1).into_bytes());
            unit.set_place(line * 1000, 900);
            unit.set_flags(unit.flags() | cibucan::unit::flags::BEGINS);
            packets.push(unit);
        }
        let described = PacketDescription {
            codec: "subrip".to_string(),
            medium: "text".to_string(),
            time_base: TimeBase::of(1, 1000),
            language: Some("eng".to_string()),
            ..PacketDescription::default()
        };
        tracks.push((described.to_map(), packets));
    }
    tracks.extend(
        more.into_iter()
            .map(|track| (track.description.to_map(), track.packets)),
    );

    let inputs = u32::try_from(tracks.len()).unwrap_or(1);
    let mut join = Join::new(&sample.container, inputs, Arc::new(|| {}))
        .map_err(|why| why.message().to_string())?;
    let mut all: Vec<(f64, u32, Unit)> = Vec::new();
    for (at, (described, packets)) in tracks.into_iter().enumerate() {
        join.described(at as u32, &described)
            .map_err(|why| why.message().to_string())?;
        let time_base = PacketDescription::of(&described)
            .map_or(TimeBase::of(1, 1000), |packets| packets.time_base);
        for packet in packets {
            all.push((seconds(packet.order(), time_base), at as u32, packet));
        }
    }
    // Every track in its time, as a container interleaves them.
    all.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let mut bytes = Vec::new();
    let mut keep = |unit: Unit| bytes.extend_from_slice(unit.bytes(0).unwrap_or(&[]));
    for (_, input, packet) in all {
        put(&mut join, input, packet, &mut keep)?;
    }
    finish(&mut join, inputs, &mut keep)?;
    Ok(bytes)
}

/// What `conversion` makes of `input`, whole.
///
/// # Errors
///
/// Why it could not be made, in words.
#[cfg(test)]
pub(crate) fn converted(
    conversion: &crate::library::Conversion,
    input: Vec<u8>,
) -> Result<Vec<u8>, String> {
    let mut made = Vec::new();
    super::conversion::run(conversion, std::io::Cursor::new(input), &mut made)?;
    Ok(made)
}

/// What [`probe`] found of one track of a container.
#[derive(Debug, Clone, PartialEq)]
pub struct Probed {
    /// `picture`, `sound` or `text`.
    pub medium: String,
    /// The codec, by the libraries' name.
    pub codec: String,
    /// Pictures or blocks of sound decoded; packets of anything else.
    pub count: usize,
    /// Seconds of the first, on the track's own clock.
    pub first: f64,
    /// Seconds where the last ends.
    pub end: f64,
    /// The pictures' size, layout and whether interlaced; the sound's channels and speakers.
    pub width: u32,
    /// Height.
    pub height: u32,
    /// Every size the pictures had, in order: more than one where it changes in the stream.
    pub sizes: Vec<(u32, u32)>,
    /// The shape of a pixel the container says, unless it is square.
    pub pixel_aspect: Option<(u32, u32)>,
    /// How far the container says to turn them, in degrees clockwise, unless not at all.
    pub rotation: Option<u32>,
    /// The pictures' layout.
    pub layout: Option<String>,
    /// Whether any picture was interlaced.
    pub interlaced: bool,
    /// The sound's channels.
    pub channels: u32,
    /// The sound's speakers.
    pub speakers: Option<Vec<String>>,
}

/// Reads `bytes` of a container back: each track, decoded when it is pictures or sound.
///
/// # Errors
///
/// A container the libraries cannot read, or a track that cannot be decoded, said in words.
pub fn probe(bytes: &[u8]) -> Result<Vec<Probed>, String> {
    let fail = |why: cibucan::guatiao::library::ProviderError| why.message().to_string();
    let mut split = Split::start(Arc::new(|| {})).map_err(fail)?;
    split.described(0, &Map::new()).map_err(fail)?;
    let mut packets: Vec<Vec<Unit>> = Vec::new();
    let take = |split: &mut Split, packets: &mut Vec<Vec<Unit>>| -> Result<(), String> {
        for output in 0..split.outputs() {
            while let Some(packet) = split.take(output).map_err(fail)? {
                if packets.len() <= output as usize {
                    packets.resize_with(output as usize + 1, Vec::new);
                }
                packets[output as usize].push(packet);
            }
        }
        Ok(())
    };
    for chunk in bytes.chunks(64 * 1024) {
        let mut unit = Some(unit_of_vec(chunk.to_vec()));
        while let Some(held) = unit.take() {
            unit = split.put(0, held).map_err(fail)?;
            take(&mut split, &mut packets)?;
            if unit.is_some() {
                std::thread::yield_now();
            }
        }
    }
    split.end(0).map_err(fail)?;
    let mut rounds = 0u64;
    while split.reading() {
        split.check().map_err(fail)?;
        take(&mut split, &mut packets)?;
        rounds += 1;
        if rounds > 50_000_000 {
            return Err("the container never ended".to_string());
        }
        std::thread::yield_now();
    }
    take(&mut split, &mut packets)?;
    packets.resize_with(split.outputs() as usize, Vec::new);
    let mut found = Vec::new();
    for (output, units) in packets.into_iter().enumerate() {
        let described = split
            .describe(output as u32)
            .ok_or("a track not described")?;
        let track = PacketDescription::of(&described).ok_or("not packets")?;
        let mut probed = Probed {
            medium: track.medium.clone(),
            codec: track.codec.clone(),
            count: units.len(),
            first: f64::INFINITY,
            end: f64::NEG_INFINITY,
            width: 0,
            height: 0,
            sizes: Vec::new(),
            pixel_aspect: track
                .pixel_aspect
                .filter(|aspect| aspect.width != aspect.height)
                .map(|aspect| (aspect.width, aspect.height)),
            rotation: track.rotation.filter(|turn| *turn != 0),
            layout: None,
            interlaced: false,
            channels: 0,
            speakers: None,
        };
        if track.medium != medium::PICTURE && track.medium != medium::SOUND {
            for unit in &units {
                probed.first = probed.first.min(seconds(unit.start(), track.time_base));
                probed.end = probed.end.max(seconds(
                    unit.start() + unit.length() as i64,
                    track.time_base,
                ));
            }
            found.push(probed);
            continue;
        }
        let packets = units.len();
        let mut decode = Decode::new(None);
        decode.described(0, &described).map_err(fail)?;
        let mut decoded = Vec::new();
        let mut said: Option<Map> = None;
        let mut sizes: Vec<(u32, u32)> = Vec::new();
        let mut keep = |unit: Unit, decode: &Decode| {
            let now = decode.describe(0);
            if let Some(picture) = now.as_ref().and_then(PictureDescription::of) {
                let size = (picture.width, picture.height);
                if sizes.last() != Some(&size) {
                    sizes.push(size);
                }
            }
            said = said.take().or(now);
            decoded.push(unit);
        };
        for unit in units {
            let mut unit = Some(unit);
            while let Some(held) = unit.take() {
                unit = decode.put(0, held).map_err(fail)?;
                while let Some(made) = decode.take(0).map_err(fail)? {
                    keep(made, &decode);
                }
            }
        }
        decode.end(0).map_err(fail)?;
        while !decode.ended(0) {
            match decode.take(0).map_err(fail)? {
                Some(made) => keep(made, &decode),
                None => std::thread::yield_now(),
            }
        }
        let said = said.ok_or_else(|| {
            format!(
                "track {output} ({}): nothing decoded of {packets} packets",
                track.codec
            )
        })?;
        probed.count = decoded.len();
        if track.medium == medium::PICTURE {
            let picture = PictureDescription::of(&said).ok_or("not pictures")?;
            let time_base = picture.time_base.unwrap_or(track.time_base);
            let step = picture
                .frame_rate
                .map_or(0.0, |rate| 1000.0 / f64::from(rate.max(1)));
            probed.sizes = sizes;
            probed.width = picture.width;
            probed.height = picture.height;
            probed.layout = Some(picture.layout.clone());
            probed.interlaced = picture.interlaced == Some(true);
            for unit in &decoded {
                let at = seconds(unit.start(), time_base);
                let length = if unit.length() > 0 {
                    seconds(unit.length() as i64, time_base)
                } else {
                    step
                };
                probed.first = probed.first.min(at);
                probed.end = probed.end.max(at + length);
            }
        } else {
            let sound = SoundDescription::of(&said).ok_or("not sound")?;
            let time_base = sound.time_base.unwrap_or(track.time_base);
            probed.channels = sound.channels;
            probed.speakers = sound.speakers.clone();
            let frame = u64::from(sound.bytes.max(1))
                * if sound.planar {
                    1
                } else {
                    u64::from(sound.channels.max(1))
                };
            for unit in &decoded {
                let samples = unit.parts().first().map_or(0, |part| part.len) / frame;
                let at = seconds(unit.start(), time_base);
                probed.first = probed.first.min(at);
                probed.end = probed
                    .end
                    .max(at + samples as f64 / f64::from(sound.sample_rate.max(1)));
            }
        }
        found.push(probed);
    }
    Ok(found)
}

/// `bytes` of any container the libraries read, written again as a plain MP4: its tables in one `moov`, at the
/// beginning (`moov_first`) or at the end, as most files are. Pictures and sound are copied, nothing else is.
///
/// # Errors
///
/// A container the libraries cannot read or write as MP4, in words.
pub fn plain_mp4(bytes: &[u8], moov_first: bool) -> Result<Vec<u8>, String> {
    written_again(bytes, "mp4", moov_first)
}

/// `bytes`, a container of any kind, written again as a Matroska file with cues, which a stream made by [`make`] cannot
/// have: they are written once its end is known.
///
/// # Errors
///
/// A container the libraries cannot read or write as Matroska, in words.
pub fn cued_matroska(bytes: &[u8]) -> Result<Vec<u8>, String> {
    written_again(bytes, "matroska", false)
}

/// `bytes` written again as a transport stream whose sound frames share packets, as a broadcast's do and the
/// program's: what [`make`] writes has one to a packet.
#[cfg(test)]
pub(crate) fn packed_ts(bytes: &[u8]) -> Result<Vec<u8>, String> {
    written_again(bytes, "mpegts", false)
}

/// `bytes` written again as `container`, through files, since its writer goes back in what it wrote.
fn written_again(bytes: &[u8], container: &str, moov_first: bool) -> Result<Vec<u8>, String> {
    use core::sync::atomic::{AtomicU32, Ordering};
    static MADE: AtomicU32 = AtomicU32::new(0);
    let name = format!(
        "cibucan-sample-{}-{}",
        std::process::id(),
        MADE.fetch_add(1, Ordering::Relaxed)
    );
    let from = std::env::temp_dir().join(format!("{name}.in"));
    let to = std::env::temp_dir().join(format!("{name}.out"));
    std::fs::write(&from, bytes).map_err(|why| why.to_string())?;
    let written = write_plain(&from, &to, container, moov_first)
        .and_then(|()| std::fs::read(&to).map_err(|why| why.to_string()));
    let _ = std::fs::remove_file(&from);
    let _ = std::fs::remove_file(&to);
    written
}

fn write_plain(
    from: &std::path::Path,
    to: &std::path::Path,
    container: &str,
    moov_first: bool,
) -> Result<(), String> {
    let said = |why: ffmpeg::Error| why.to_string();
    let mut input = format::input(&from).map_err(said)?;
    let mut output = format::output_as(&to, container).map_err(said)?;
    let mut map = Vec::new();
    for stream in input.streams() {
        let kind = stream.parameters().medium();
        if !matches!(
            kind,
            ffmpeg::media::Type::Video | ffmpeg::media::Type::Audio
        ) {
            map.push(None);
            continue;
        }
        let mut made = output
            .add_stream(ffmpeg::encoder::find(ffmpeg::codec::Id::None))
            .map_err(said)?;
        made.set_parameters(stream.parameters());
        made.set_time_base(stream.time_base());
        map.push(Some((made.index(), stream.time_base())));
    }
    let mut options = ffmpeg::Dictionary::new();
    // How long a transport stream's writer may hold sound to fill a packet: the program's own.
    if container == "mpegts" {
        options.set("max_delay", "700000");
    }
    if moov_first {
        options.set("movflags", "faststart");
    }
    output.write_header_with(options).map_err(said)?;
    let bases: Vec<Option<(usize, ffmpeg::Rational, ffmpeg::Rational)>> = map
        .iter()
        .map(|mapped| {
            mapped.map(|(index, from)| {
                (
                    index,
                    from,
                    output
                        .stream(index)
                        .map_or(from, |stream| stream.time_base()),
                )
            })
        })
        .collect();
    for (stream, mut packet) in input.packets() {
        let Some(Some((index, from, to))) = bases.get(stream.index()).copied() else {
            continue;
        };
        packet.rescale_ts(from, to);
        packet.set_position(-1);
        packet.set_stream(index);
        packet.write_interleaved(&mut output).map_err(said)?;
    }
    output.write_trailer().map_err(said)
}
