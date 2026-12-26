//! Streams made by the libraries themselves, for proofs and benches: nothing binary is kept, every input is made
//! where it is used, with the encoders this build has.

use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;

use cibucan::unit::Unit;
use ffmpeg::{format, frame};
use ffmpeg_next as ffmpeg;

use super::colour::Colour;
use super::parts::{Asked, Encode, Join, Part};
use super::{Library, test_sound, test_sound_description};
use crate::raw;
use cibucan_media::forms::{PictureDescription, TimeBase, layout};

/// What to make.
#[derive(Debug, Clone)]
pub struct Sample {
    /// The container's type: `video/mp2t`, `video/mp4`, `video/x-matroska`.
    pub container: String,
    /// The picture's width.
    pub width: u32,
    /// Its height.
    pub height: u32,
    /// Pictures a second.
    pub rate: u32,
    /// How many pictures.
    pub pictures: u32,
    /// Busy: every picture new noise, the hardest to encode; else a still scene with a little movement.
    pub busy: bool,
    /// Whether it has a sound track as well.
    pub sound: bool,
    /// The encoder, by the libraries' name; else the first that encodes H.264 here.
    pub encoder: Option<String>,
    /// Bits a second of the picture.
    pub bit_rate: Option<u64>,
    /// Seconds of sound before the first picture: one track far ahead of the other.
    pub sound_lead: u32,
}

impl Sample {
    /// A sample of `container` at this size: 25 a second, two seconds, still, with sound.
    pub fn new(container: &str, width: u32, height: u32) -> Sample {
        Sample {
            container: container.to_string(),
            width,
            height,
            rate: 25,
            pictures: 50,
            busy: false,
            sound: true,
            encoder: None,
            bit_rate: None,
            sound_lead: 0,
        }
    }
}

/// A picture of `width` by `height`, the `at`-th of a sample.
fn picture(width: u32, height: u32, at: i64, busy: bool, seed: &mut u64) -> Option<Unit> {
    let mut made = frame::Video::new(format::Pixel::YUV420P, width, height);
    for plane in 0..3 {
        let stride = made.stride(plane);
        let (columns, rows) = if plane == 0 {
            (width as usize, height as usize)
        } else {
            (width.div_ceil(2) as usize, height.div_ceil(2) as usize)
        };
        let data = made.data_mut(plane);
        for y in 0..rows {
            let row = &mut data[y * stride..y * stride + columns];
            if busy {
                for byte in row.iter_mut() {
                    // A cheap generator: what matters is that no two pictures, or places, are alike.
                    *seed ^= *seed << 13;
                    *seed ^= *seed >> 7;
                    *seed ^= *seed << 17;
                    *byte = (*seed >> 24) as u8;
                }
            } else if plane == 0 {
                for (x, byte) in row.iter_mut().enumerate() {
                    *byte = ((x + y) as i64 + at * 2) as u8;
                }
            } else {
                row.fill(128);
            }
        }
    }
    made.set_pts(Some(at));
    raw::picture_unit(&mut made)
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

/// Makes `sample` with the encoders `library` found.
///
/// # Errors
///
/// No encoder of H.264 here, or the libraries failed.
pub fn make(library: &Library, sample: &Sample) -> Result<Vec<u8>, String> {
    let found = library.found()?;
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
    let global_header = !sample.container.ends_with("mp2t");
    let asked = Asked {
        bit_rate: sample.bit_rate,
        global_header,
        keyframe_ms: 2000,
        b_frames: None,
        colour: Colour::default(),
    };
    let description = PictureDescription {
        width: sample.width,
        height: sample.height,
        layout: layout::YUV420P.to_string(),
        frame_rate: Some(sample.rate * 1000),
        interlaced: Some(false),
        surface: None,
        time_base: Some(TimeBase::of(1, sample.rate)),
        detail: None,
        ..PictureDescription::default()
    }
    .to_map();
    let mut pictures = Encode::new(&encoder, true, asked.clone());
    pictures
        .described(0, &description)
        .map_err(|why| why.message().to_string())?;
    let mut picture_packets = Vec::new();
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    for at in 0..i64::from(sample.pictures) {
        let made = picture(sample.width, sample.height, at, sample.busy, &mut seed)
            .ok_or("a picture does not fit a unit")?;
        put(&mut pictures, 0, made, &mut |packet| {
            picture_packets.push(packet)
        })?;
    }
    finish(&mut pictures, 1, &mut |packet| picture_packets.push(packet))?;
    // The pictures begin after the sound's lead, on their own clock (`1/rate`).
    let lead = i64::from(sample.sound_lead) * i64::from(sample.rate);
    for packet in &mut picture_packets {
        let (start, order, length) = (packet.start(), packet.order(), packet.length());
        packet.set_place(start + lead, length);
        packet.set_order(order + lead);
    }
    let mut descriptions = alloc::vec![
        pictures
            .describe(0)
            .ok_or("the pictures were not described")?
    ];

    let mut sound_packets = Vec::new();
    if sample.sound {
        let mut sound = Encode::new("aac", false, asked);
        sound
            .described(0, &test_sound_description())
            .map_err(|why| why.message().to_string())?;
        let blocks = (i64::from(sample.pictures) + lead) * 48 / i64::from(sample.rate);
        for at in 0..blocks {
            let block = test_sound(at).ok_or("a block of sound does not fit a unit")?;
            put(&mut sound, 0, block, &mut |packet| {
                sound_packets.push(packet)
            })?;
        }
        finish(&mut sound, 1, &mut |packet| sound_packets.push(packet))?;
        descriptions.push(sound.describe(0).ok_or("the sound was not described")?);
    }

    let tracks = descriptions.len() as u32;
    let mut join = Join::new(&sample.container, tracks, Arc::new(|| {}))
        .map_err(|why| why.message().to_string())?;
    for (at, described) in descriptions.iter().enumerate() {
        join.described(at as u32, described)
            .map_err(|why| why.message().to_string())?;
    }
    let mut bytes = Vec::new();
    let mut keep = |unit: Unit| bytes.extend_from_slice(unit.bytes(0).unwrap_or(&[]));
    // Each track in its time, about: pictures at `rate` a second, sound in blocks of 1000 at 48 kHz.
    let mut sounds = sound_packets.into_iter().peekable();
    for (at, packet) in picture_packets.into_iter().enumerate() {
        let until = (at as i64 + lead) * 48_000 / i64::from(sample.rate);
        while let Some(sound) = sounds.next_if(|sound| sound.start() <= until) {
            put(&mut join, 1, sound, &mut keep)?;
        }
        put(&mut join, 0, packet, &mut keep)?;
    }
    for sound in sounds {
        put(&mut join, 1, sound, &mut keep)?;
    }
    finish(&mut join, tracks, &mut keep)?;
    Ok(bytes)
}
