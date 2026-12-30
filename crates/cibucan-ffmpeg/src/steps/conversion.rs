//! A whole conversion of one container's bytes into another's, on the engine's parts: the tracks a [`Conversion`]
//! takes, each handed on or decoded, filtered and encoded, or a picture made for sound that has none, all to one
//! join. Its input is read on the split's own thread and its picture decoded on another; everything else, and the
//! writing, is done on the caller's. On a clock that is kept the parts run on a thread of their own and the caller only
//! writes: a clock that went back ends the input there, and what came before it is finished and written first.

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use core::time::Duration;
use std::io::{Read, Write};
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Instant;

use cibucan::guatiao::library::ProviderError;
use cibucan::model::Limit;
use cibucan::unit::Unit;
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
use crate::arguments::{Keyframes, Sides, audio_encoder, sides, system_decoders, system_encoders};
use crate::hardware::Api;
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
pub(super) fn reading(conversion: &Conversion) -> Reading {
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
        // Only an encoder is told that the input is all there; a picture handed on is taken as it comes.
        live: !matches!(&conversion.picture, Picture::Encoded(encoding) if encoding.ahead),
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

/// The decoder of the picture `encoding` encodes: on `device` when one is given, else one of `systems` or FFmpeg's.
pub(super) fn picture_decoder(
    device: Option<(Arc<raw::Device>, String)>,
    systems: &[&str],
    encoding: &Encoding,
) -> Decode {
    let decode = match device {
        Some(device) => Decode::new(Some(device)),
        None => Decode::trying_system(systems),
    };
    // An encoder that may not look ahead is fed as the input is made: nothing before it holds pictures back.
    decode.over_damage().live(!encoding.ahead)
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

/// `encode` on the device `encoding` names, where its encoder is told one by the device it is given.
fn on_its_device(encode: Encode, encoding: &Encoding) -> Result<Encode, String> {
    let Some(device) = &encoding.device else {
        return Ok(encode);
    };
    let told = ["_qsv", "_nvenc"]
        .iter()
        .any(|suffix| device.encoder.ends_with(suffix));
    match (Api::of_encoder(&device.encoder), &device.which) {
        (Some(api), Some(which)) if told => {
            let opened = raw::Device::open(api.hwaccel(), Some(which))?;
            Ok(encode.on(Arc::new(opened)))
        }
        _ => Ok(encode),
    }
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

/// What a picture's sides are held to before it is known which of `names` opens: what Android's asks where it is one
/// of them, else what every one of them asks. One that asks more than the others fits the pictures itself.
fn sides_for(names: &[&str]) -> Sides {
    let mut here: Vec<&&str> = names
        .iter()
        .filter(|name| crate::library::encodes(name))
        .collect();
    here.sort_by_key(|name| (!name.ends_with("_mediacodec"), sides(name).of));
    sides(here.first().map_or("", |name| **name))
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
                        let device = Some((Arc::new(device), kind.clone()));
                        let decode = picture_decoder(device, systems, encoding);
                        let surfaces = parts.after(from, "decode on a device", decode);
                        parts.after(surfaces, "download", Download::new())
                    }
                    None => {
                        let decode = picture_decoder(None, systems, encoding);
                        let decode = Apart::new(decode, Arc::clone(&wake)).map_err(said)?;
                        parts.after(from, "decode", decode)
                    }
                };
                let mut filter = Filter::new(true, holds_of(encoding), Colour::default())
                    .in_multiples(sides_for(&names));
                let asked = asked_of_picture(conversion, encoding, Some(&track));
                if asked.global_header || conversion.keep_size {
                    filter = filter.in_its_first_size();
                }
                let filtered = parts.after(decoded, "filter.picture", filter);
                let encode = on_its_device(Encode::trying(&names, true, asked), encoding)?;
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
                let encode = on_its_device(Encode::trying(&names, true, asked), encoding)?;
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

/// Why a conversion stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Stopped {
    /// The input's clock went back far where the output keeps it, and all that came before is written: a host asks
    /// for this case by its code.
    WentBack,
    /// Anything else, in words.
    Failed(String),
}

/// The words of [`Stopped::WentBack`].
const WENT_BACK: &str = "the input's clock went back, and the output keeps it";

impl Stopped {
    /// As an error, `otherwise` saying what any other case than a clock that went back is.
    pub(crate) fn error(&self, otherwise: fn(&str) -> ProviderError) -> ProviderError {
        match self {
            Stopped::WentBack => cibucan::error::clock_went_back(WENT_BACK),
            Stopped::Failed(why) => otherwise(why),
        }
    }
}

impl core::fmt::Display for Stopped {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Stopped::WentBack => WENT_BACK,
            Stopped::Failed(why) => why,
        })
    }
}

impl From<String> for Stopped {
    fn from(why: String) -> Stopped {
        Stopped::Failed(why)
    }
}

impl From<Stopped> for String {
    fn from(why: Stopped) -> String {
        why.to_string()
    }
}

/// Once a kept clock went back: how long an input that gives nothing is still waited for, for what tracks have of
/// before the jump.
const SILENT: Duration = Duration::from_secs(2);
/// Once a kept clock went back and the input is read: how long the parts may go without moving anything before they
/// are left behind, what they held with them. Time spent writing the output is not counted.
const FINISH_WITHIN: Duration = Duration::from_secs(10);
/// How often a run on a kept clock is looked at.
const TICK: Duration = Duration::from_millis(100);

/// Converts `input` into `output` until the input is over. Returns then, or with why it could not go on.
pub(crate) fn run(
    conversion: &Conversion,
    input: impl Read + Send + 'static,
    mut output: impl Write,
) -> Result<(), Stopped> {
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
    let unwritten =
        |why: std::io::Error| Stopped::Failed(format!("the output could not be written: {why}"));
    let mut written = false;
    let write = |unit: Unit| {
        let bytes = unit.bytes(0).unwrap_or(&[]);
        written |= !bytes.is_empty();
        output.write_all(bytes).map_err(unwritten)?;
        output.flush().map_err(unwritten)
    };
    // Only a clock that is kept can go back and stop the conversion.
    if reading(conversion).clock == Clock::Kept {
        aside(conversion, split, bell, wake, write)?;
    } else {
        let mut pipeline = pipeline_of(conversion, split, wake)?;
        pump(&mut pipeline, &bell, write)?;
    }
    if written {
        Ok(())
    } else {
        Err(Stopped::Failed(
            "the input ended before it had shown anything".to_string(),
        ))
    }
}

/// Runs `pipeline` to its end, giving `give` each unit as soon as it is made.
fn pump(
    pipeline: &mut Pipeline,
    bell: &Bell,
    mut give: impl FnMut(Unit) -> Result<(), Stopped>,
) -> Result<(), Stopped> {
    loop {
        let seen = bell.count();
        while let Some(unit) = pipeline
            .next_unit()
            .map_err(|why| Stopped::Failed(said(why)))?
        {
            give(unit)?;
        }
        if pipeline.over() {
            return Ok(());
        }
        bell.wait_since(seen);
    }
}

/// What the thread that runs the parts sends.
#[expect(
    clippy::large_enum_variant,
    reason = "one waits at a time, and most are units"
)]
enum Made {
    Unit(Unit),
    Over(Result<(), Stopped>),
}

/// Runs the parts of a conversion on a thread of their own and writes here, so that once the clock went back one that
/// fails or hangs is not waited for: the answer is then the clock's, whatever became of the parts.
fn aside(
    conversion: &Conversion,
    split: Split,
    bell: Arc<Bell>,
    wake: Wake,
    mut write: impl FnMut(Unit) -> Result<(), Stopped>,
) -> Result<(), Stopped> {
    let ending = split.ending();
    let moved = Arc::new(AtomicU64::new(0));
    let (send, made) = sync_channel(1);
    let (conversion, beat) = (conversion.clone(), Arc::clone(&moved));
    std::thread::Builder::new()
        .name("cibucan FFmpeg run".to_string())
        .spawn(move || {
            let went = pipeline_of(&conversion, split, wake)
                .map_err(Stopped::Failed)
                .and_then(|pipeline| {
                    pump(&mut pipeline.beating(beat), &bell, |unit| {
                        send.send(Made::Unit(unit))
                            .map_err(|_| Stopped::Failed("nobody takes the output".to_string()))
                    })
                });
            let _ = send.send(Made::Over(went));
        })
        .map_err(|why| Stopped::Failed(format!("no thread for the run: {why}")))?;
    let (mut quiet, mut seen) = (Instant::now(), 0);
    let over = |went: Result<(), Stopped>| {
        if ending.went_back() {
            Err(Stopped::WentBack)
        } else {
            went
        }
    };
    loop {
        match made.recv_timeout(TICK) {
            Ok(Made::Unit(unit)) => {
                write(unit)?;
                // A reader that is slow takes its time: none of it is the parts'.
                quiet = Instant::now();
            }
            Ok(Made::Over(went)) => return over(went),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return over(Err(Stopped::Failed(
                    "a part of the run stopped".to_string(),
                )));
            }
        }
        if ending.went_back() {
            let now = moved.load(Ordering::Relaxed);
            if ending.awaits(SILENT) || now != seen {
                (quiet, seen) = (Instant::now(), now);
            } else if quiet.elapsed() >= FINISH_WITHIN {
                return Err(Stopped::WentBack);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;

    use cibucan::guatiao::library::ProviderError;
    use cibucan_media::limits::{Limits, MAX_HEIGHT};
    use cibucan_media::testing::drive;
    use cibucan_media::{ByteConverter, Spec, StreamSpec, readiness};

    use super::super::parts::{Encode, Part};
    use super::super::sample::{self, Sample};
    use super::Encoding;
    use crate::{FfmpegConfig, FfmpegConverter};

    /// The preset whose encoder takes every picture and gives nothing.
    const GIVES_NOTHING: &str = "gives nothing";

    /// The presets whose encoder fails, or never comes back, when its input ends.
    const FAILS_AT_ITS_END: &str = "fails at its end";
    const HANGS_AT_ITS_END: &str = "hangs at its end";

    /// `encode`, which gives nothing, or fails or hangs at its end, where `encoding` says that preset.
    pub(super) fn standing_in(mut encode: Encode, encoding: &Encoding) -> Encode {
        match encoding.preset.as_str() {
            GIVES_NOTHING => encode.stand_in(|_| false),
            FAILS_AT_ITS_END => {
                encode.stand_in_at_end(|| Err(cibucan::error::internal("it fails at its end")));
            }
            HANGS_AT_ITS_END => encode.stand_in_at_end(|| {
                loop {
                    std::thread::park();
                }
            }),
            _ => {}
        }
        encode
    }

    /// Why a session of `spec` given all of `input` stopped.
    fn stopped_by(engine: &FfmpegConverter, spec: Spec, input: &[u8]) -> ProviderError {
        let mut session = engine.open(spec).expect("a session");
        let mut buffer = alloc::vec![0u8; 64 * 1024];
        let mut written = 0;
        loop {
            let offering = if written < input.len() {
                readiness::WRITABLE
            } else {
                0
            };
            let state = match session.poll(readiness::READABLE | offering, 100) {
                Ok(state) => state,
                Err(why) => return why,
            };
            if state & offering != 0 {
                match session.write(&input[written..]) {
                    Ok(taken) => written += usize::try_from(taken).expect("what was taken"),
                    Err(why) => return why,
                }
            }
            if state & readiness::READABLE != 0 {
                if let Err(why) = session.read(&mut buffer) {
                    return why;
                }
            } else {
                assert!(state & readiness::ENDED == 0, "it ended");
            }
        }
    }

    #[test]
    fn a_part_that_fails_or_hangs_at_a_clock_that_went_back_neither_hides_it_nor_holds_the_session()
    {
        let once = sample::make(
            super::super::tests::library(),
            &Sample::new("video/mp2t", 320, 180),
        )
        .expect("made");
        // Twice over: the second begins two seconds before the first ended.
        let input = [once.as_slice(), once.as_slice()].concat();
        let spec = Spec {
            from: "video/mp2t; codecs=\"avc1, mp4a.40.2\"".to_string(),
            to: "video/mp2t; codecs=\"avc1, mp4a.40.2\"".to_string(),
            limits: Limits::new().with(MAX_HEIGHT, 90),
            stream: Some(StreamSpec {
                keep_clock: Some(true),
                ..StreamSpec::default()
            }),
            ..Spec::default()
        };
        cibucan::testing::within(120, move || {
            stopped_each_way(&spec, &input);
        });
    }

    fn stopped_each_way(spec: &Spec, input: &[u8]) {
        for preset in ["ultrafast", FAILS_AT_ITS_END, HANGS_AT_ITS_END] {
            let engine = FfmpegConverter::try_from(FfmpegConfig {
                mode: Some("library".to_string()),
                hardware: "off".to_string(),
                preset: preset.to_string(),
                ..FfmpegConfig::default()
            })
            .expect("a configuration");
            let why = stopped_by(&engine, spec.clone(), input);
            assert!(
                cibucan::error::is_clock_went_back(&why),
                "{preset}: {why:?}"
            );
        }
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
