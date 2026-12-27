//! A whole conversion of one container's bytes into another's, on the engine's parts: the tracks a [`Conversion`]
//! takes, each handed on or decoded, filtered and encoded, or a picture made for sound that has none, all to one
//! join. Its input is read on the split's own thread and its picture decoded on another; everything else, and the
//! writing, is done on the caller's.

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::time::Duration;
use std::io::{Read, Write};
use std::sync::{Condvar, Mutex, PoisonError};

use cibucan::guatiao::library::ProviderError;
use cibucan::model::Limit;
use cibucan_media::formats::medium;
use cibucan_media::forms::{PacketDescription, layout};

use super::Pipeline;
use super::apart::Apart;
use super::colour::Colour;
use super::parts::{
    Asked, Blank, Decode, Download, Encode, Filter, Join, Part, Reading, Sounds, Split, Tracks,
    Wake, Writing,
};
use super::pipeline::Place;
use super::rules::Clock;
use super::{picture_property, sound_property};
use crate::arguments::{Keyframes, audio_encoder, system_decoders, system_encoders};
use crate::library::{Conversion, Encoding, Picture, Sound, own_encoder};
use crate::media::container;
use crate::raw;

/// How long an input is looked at to know its tracks, in microseconds: what is waited before the first byte out. A
/// picture handed on into a container that describes it first is looked at until it has shown what it is, which it
/// does at a key frame.
const LOOK: u32 = 2_000_000;
const LOOK_FOR_A_KEY_FRAME: u32 = 6_000_000;

/// Packets that may wait for a track to show itself, once they have waited this long: a broadcast's guide may name
/// a sound that is never sent.
const PATIENCE: (usize, Duration) = (1200, Duration::from_secs(10));

/// Rung whenever a part has something or room: a count, so that a ring while nobody waits is seen.
#[derive(Default)]
struct Bell {
    rung: Mutex<u64>,
    changed: Condvar,
}

impl Bell {
    fn ring(&self) {
        *self.rung.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.changed.notify_all();
    }

    fn count(&self) -> u64 {
        *self.rung.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until it was rung since it was at `seen`.
    fn wait_since(&self, seen: u64) {
        let mut rung = self.rung.lock().unwrap_or_else(PoisonError::into_inner);
        while *rung == seen {
            rung = self
                .changed
                .wait(rung)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// The parts of a run and where each one's units go, as they are put together.
#[derive(Default)]
struct Parts {
    parts: Vec<Box<dyn Part>>,
    names: Vec<String>,
    routes: Vec<(Place, Place)>,
}

impl Parts {
    fn add(&mut self, name: &str, part: impl Part + 'static) -> usize {
        self.parts.push(Box::new(part));
        self.names.push(name.to_string());
        self.parts.len() - 1
    }

    /// Adds `part`, fed what `from` gives; answers its first output.
    fn after(&mut self, from: (usize, u32), name: &str, part: impl Part + 'static) -> (usize, u32) {
        let at = self.add(name, part);
        self.routes.push((from, (at, 0)));
        (at, 0)
    }
}

/// The type of the container `conversion` writes.
fn essence(conversion: &Conversion) -> &'static str {
    let seen = conversion.picture != Picture::None;
    match conversion.container.as_str() {
        container::MP4 if seen => "video/mp4",
        container::MP4 => "audio/mp4",
        container::MATROSKA if seen => "video/x-matroska",
        container::MATROSKA => "audio/x-matroska",
        container::ADTS => "audio/aac",
        container::MP3 => "audio/mpeg",
        _ => "video/mp2t",
    }
}

/// How `conversion` reads its input.
fn reading(conversion: &Conversion) -> Reading {
    let clock = match (conversion.keep_clock, conversion.tracks.began_ms) {
        (true, Some(began_ms)) => Clock::Began(began_ms),
        (true, None) => Clock::Kept,
        (false, _) => Clock::Counted,
    };
    let looked_for = conversion.picture == Picture::AsItIs && !in_band(conversion);
    Reading {
        clock,
        tracks: Tracks::Of {
            picture: matches!(conversion.picture, Picture::AsItIs | Picture::Encoded(_))
                .then_some(conversion.tracks.picture),
            sounds: if conversion.every_sound {
                Sounds::Every
            } else {
                Sounds::Number(conversion.tracks.sound)
            },
        },
        look: Some(if looked_for {
            LOOK_FOR_A_KEY_FRAME
        } else {
            LOOK
        }),
        damaged: true,
        shown: matches!(conversion.picture, Picture::Encoded(_)),
    }
}

/// Whether the container says what its tracks are again and again, in them, rather than once, first.
fn in_band(conversion: &Conversion) -> bool {
    conversion.container == container::MPEG_TS
}

/// What an encoder of `conversion`'s picture is asked, for pictures of `track` (`None` for pictures made here).
fn asked_of_picture(
    conversion: &Conversion,
    encoding: &Encoding,
    track: Option<&PacketDescription>,
) -> Asked {
    // Where key frames go for an input whose codec nobody said: found out here, where its picture is known.
    let keyframes = match (encoding.keyframes, track) {
        (Keyframes::Found { .. }, Some(track)) if track.codec == encoding.codec => {
            Keyframes::Source
        }
        (Keyframes::Found { began_ms }, _) => Keyframes::Clock { began_ms },
        (rule, _) => rule,
    };
    Asked {
        bit_rate: encoding.kbps.map(|kbps| u64::from(kbps) * 1000),
        global_header: !in_band(conversion),
        keyframes: Some(keyframes),
        rate_from_times: track.is_some(),
        preset: Some(encoding.preset.clone()),
        low_latency: !encoding.ahead,
        // Shown in the order they are coded, looked ahead at or not: a place to cut has no picture after it that is shown
        // before it.
        b_frames: encoding.ahead.then_some(0),
        to_quality: true,
        language: track.and_then(|track| track.language.clone()),
        ..Asked::default()
    }
}

/// The encoders tried for `encoding`, FFmpeg's own last; on a device, its alone.
fn encoders_of(encoding: &Encoding) -> Vec<&str> {
    if let Some(device) = &encoding.device {
        return alloc::vec![device.encoder.as_str()];
    }
    let systems = system_encoders(&encoding.codec).iter().copied();
    let own = own_encoder(&encoding.codec);
    systems.filter(|_| encoding.system).chain(own).collect()
}

/// What the picture of `encoding` is held to: upright, eight bits and 4:2:0, which every player of it decodes, laid
/// out as its encoder takes it.
fn holds_of(encoding: &Encoding) -> Vec<Limit> {
    let laid_out = match encoding.device {
        Some(_) => layout::NV12,
        None => layout::YUV420P,
    };
    let mut holds = alloc::vec![
        Limit::exactly(picture_property::ROTATION, 0u64),
        Limit::exactly(picture_property::LAYOUT, laid_out),
    ];
    if encoding.deinterlace {
        holds.push(Limit::exactly(picture_property::INTERLACED, false));
    }
    for (name, most) in [
        (picture_property::WIDTH, encoding.max_width),
        (picture_property::HEIGHT, encoding.max_height),
        (picture_property::FRAME_RATE, encoding.max_fps_milli),
    ] {
        holds.extend(most.map(|most| Limit::at_most(name, u64::from(most))));
    }
    holds
}

/// What a picture's sides are whole multiples of, for whichever of `names` opens: two, or Android's sixteen, which
/// is otherwise given a larger picture whose end only what reads every frame knows.
fn multiples_for(names: &[&str]) -> u32 {
    let androids = names
        .iter()
        .any(|name| name.ends_with("_mediacodec") && crate::library::encodes(name));
    if androids { 16 } else { 2 }
}

/// The run `conversion` is, on a split whose head was read.
fn pipeline_of(conversion: &Conversion, split: Split, wake: Wake) -> Result<Pipeline, String> {
    let mut picture = None;
    let mut sounds = Vec::new();
    for output in 0..split.outputs() {
        let described = split
            .describe(output)
            .and_then(|described| PacketDescription::of(&described))
            .ok_or("a track that was not described")?;
        if described.medium == medium::PICTURE {
            picture = Some((output, described));
        } else {
            sounds.push((output, described));
        }
    }
    let mut parts = Parts::default();
    let split = parts.add("split", split);
    let mut heard: Vec<((usize, u32), PacketDescription)> = sounds
        .into_iter()
        .map(|(output, described)| ((split, output), described))
        .collect();

    // What feeds each input of the join, the picture first.
    let mut joined = Vec::new();
    match &conversion.picture {
        Picture::None => {}
        Picture::AsItIs => joined.extend(picture.map(|(output, _)| (split, output))),
        Picture::Encoded(encoding) => {
            if let Some((output, track)) = picture {
                let systems = system_decoders(&track.codec);
                let systems = if encoding.system { systems } else { &[] };
                let names = encoders_of(encoding);
                let from = (split, output);
                let device = encoding.device.as_ref();
                let decoded = match device.and_then(|on| Some((on.decoder.as_ref()?, &on.which))) {
                    Some((kind, which)) => {
                        let device = raw::Device::open(kind, which.as_deref())?;
                        let decode = Decode::new(Some((Arc::new(device), kind.clone())));
                        let surfaces =
                            parts.after(from, "decode on a device", decode.over_damage());
                        parts.after(surfaces, "download", Download::new())
                    }
                    None => {
                        let decode = Decode::trying_system(systems).over_damage();
                        let decode = Apart::new(decode, Arc::clone(&wake)).map_err(said)?;
                        parts.after(from, "decode", decode)
                    }
                };
                let mut filter = Filter::new(true, holds_of(encoding), Colour::default())
                    .in_multiples(multiples_for(&names));
                let asked = asked_of_picture(conversion, encoding, Some(&track));
                if asked.global_header {
                    // The container says the size once.
                    filter = filter.in_its_first_size();
                }
                let filtered = parts.after(decoded, "filter.picture", filter);
                let encode = Encode::trying(&names, true, asked);
                #[cfg(test)]
                let encode = tests::standing_in(encode, encoding);
                joined.push(parts.after(filtered, "encode", encode));
            }
        }
        Picture::Blank(encoding) => {
            if let Some((sound, _)) = heard.first_mut() {
                let (blank, _) = parts.after(*sound, "blank", Blank::new());
                *sound = (blank, 1);
                let names = encoders_of(encoding);
                let asked = asked_of_picture(conversion, encoding, None);
                let encode = Encode::trying(&names, true, asked);
                joined.push(parts.after((blank, 0), "encode", encode));
            }
        }
    }
    for (from, track) in heard {
        joined.push(match &conversion.sound {
            Sound::AsItIs => from,
            Sound::Encoded {
                codec,
                kbps,
                channels,
            } => {
                let name = audio_encoder(codec).ok_or("there is no encoder for the sound")?;
                let mut from = parts.after(from, "decode.sound", Decode::new(None).over_damage());
                if let Some(most) = channels {
                    let holds =
                        alloc::vec![Limit::at_most(sound_property::CHANNELS, u64::from(*most))];
                    let mixed = Filter::new(false, holds, Colour::default());
                    from = parts.after(from, "filter.sound", mixed);
                }
                let asked = Asked {
                    bit_rate: Some(u64::from(*kbps) * 1000),
                    global_header: !in_band(conversion),
                    language: track.language,
                    one_sound: true,
                    ..Asked::default()
                };
                parts.after(from, "encode", Encode::trying(&[name], false, asked))
            }
        });
    }
    if joined.is_empty() {
        return Err("the input has nothing this conversion takes".to_string());
    }
    let writing = Writing {
        keeps_clock: conversion.keep_clock,
        fragment_ms: conversion.fragment_ms,
        handed_on: conversion.picture == Picture::AsItIs || conversion.sound == Sound::AsItIs,
        patience: Some(PATIENCE),
        prompt: true,
    };
    let tracks = u32::try_from(joined.len()).unwrap_or(u32::MAX);
    let join = Join::with(essence(conversion), tracks, Arc::clone(&wake), writing).map_err(said)?;
    let join = parts.add("join", join);
    for (input, from) in (0..).zip(joined) {
        parts.routes.push((from, (join, input)));
    }
    Ok(Pipeline::of_parts(
        parts.parts,
        parts.names,
        &parts.routes,
        wake,
    ))
}

#[allow(clippy::needless_pass_by_value)]
fn said(why: ProviderError) -> String {
    why.message().to_string()
}

/// Converts `input` into `output` until the input is over. Returns then, or with why it could not go on.
pub(crate) fn run(
    conversion: &Conversion,
    input: impl Read + Send + 'static,
    mut output: impl Write,
) -> Result<(), String> {
    super::started()?;
    let bell = Arc::new(Bell::default());
    let wake: Wake = {
        let bell = Arc::clone(&bell);
        Arc::new(move || bell.ring())
    };
    let split =
        Split::over(Box::new(input), Arc::clone(&wake), reading(conversion)).map_err(said)?;
    loop {
        let seen = bell.count();
        if split.headed().map_err(said)? {
            break;
        }
        bell.wait_since(seen);
    }
    let mut pipeline = pipeline_of(conversion, split, wake)?;
    let unwritten = |why: std::io::Error| format!("the output could not be written: {why}");
    let mut written = false;
    loop {
        let seen = bell.count();
        while let Some(unit) = pipeline.next_unit().map_err(said)? {
            let bytes = unit.bytes(0).unwrap_or(&[]);
            written |= !bytes.is_empty();
            output.write_all(bytes).map_err(unwritten)?;
            output.flush().map_err(unwritten)?;
        }
        if pipeline.over() {
            break;
        }
        bell.wait_since(seen);
    }
    if written {
        Ok(())
    } else {
        Err("the input ended before it had shown anything".to_string())
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;

    use cibucan_media::limits::{Limits, MAX_HEIGHT};
    use cibucan_media::testing::drive;
    use cibucan_media::{ByteConverter, Spec};

    use super::super::parts::{Encode, Part};
    use super::super::sample::{self, Sample};
    use super::Encoding;
    use crate::{FfmpegConfig, FfmpegConverter};

    /// The preset whose encoder takes every picture and gives nothing.
    const GIVES_NOTHING: &str = "gives nothing";

    /// `encode`, which gives nothing where `encoding` says that preset.
    pub(super) fn standing_in(mut encode: Encode, encoding: &Encoding) -> Encode {
        if encoding.preset == GIVES_NOTHING {
            encode.stand_in(|_| false);
        }
        encode
    }

    #[test]
    fn a_session_whose_encoder_gives_nothing_fails() {
        let input = sample::make(
            super::super::tests::library(),
            &Sample::new("video/mp2t", 320, 180),
        )
        .expect("made");
        let spec = Spec {
            from: "video/mp2t; codecs=\"avc1, mp4a.40.2\"".to_string(),
            to: "video/mp4; codecs=\"avc1, mp4a.40.2\"".to_string(),
            limits: Limits::new().with(MAX_HEIGHT, 90),
            ..Spec::default()
        };
        let run = |preset: &str| {
            let engine = FfmpegConverter::try_from(FfmpegConfig {
                mode: Some("library".to_string()),
                hardware: "off".to_string(),
                preset: preset.to_string(),
                ..FfmpegConfig::default()
            })
            .expect("a configuration");
            let mut session = engine.open(spec.clone()).expect("a session");
            let within = core::time::Duration::from_secs(60);
            drive(&mut *session, &input, within).map_err(|why| why.to_string())
        };
        assert!(run("ultrafast").is_ok_and(|output| !output.is_empty()));
        let why = run(GIVES_NOTHING).expect_err("not finished");
        assert!(why.contains("gave no packet"), "{why}");
    }
}
