//! A transformation as an `ffmpeg` command line.
//!
//! The stream comes in on standard input and leaves on standard output.
//! Whatever the specification does not ask to change is copied, so a
//! request that only changes the audio never touches the video. Video
//! that is encoded again is encoded on a graphics device when the
//! settings name one, and on the processor otherwise.
//!
//! A picture can be left out, for the sound alone, and one can be made
//! for a stream that has none: a black frame a few times a second, which
//! costs next to nothing to encode and is all a player needs to agree to
//! play.

use core::fmt;

pub use crate::hardware::Hardware;
use crate::media::{ProcessSpec, StreamInfo, audio, container, video};

/// What is not in a [`ProcessSpec`] and still shapes the command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The speed-for-size preset of the x264 and x265 encoders.
    pub preset: String,
    /// The bitrate audio is encoded at, in kilobits per second.
    pub audio_kbps: u32,
    /// The device to decode and encode video on, or `None` for the
    /// processor.
    pub hardware: Option<Hardware>,
    /// Whether every sound track of the input is kept, where what is
    /// written can carry more than one: a broadcast's second language
    /// is then there for a player to choose. Otherwise the first only.
    pub every_sound: bool,
    /// Whether the system's own codecs are tried before FFmpeg's, in a
    /// conversion on the libraries: the encoder and the decoder a phone,
    /// a television or a desktop has for itself, in hardware where it
    /// has any.
    pub system: bool,
    /// The encoders the build has, by FFmpeg's names: a processor's encoder is chosen from them. Empty: the usual
    /// ones are assumed.
    pub have: Vec<String>,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            preset: "veryfast".to_string(),
            audio_kbps: 160,
            hardware: None,
            every_sound: false,
            system: true,
            have: Vec::new(),
        }
    }
}

/// Something a specification asks for that this cannot produce.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// A container that is not one stream of bytes, or not known.
    Container(String),
    /// A video codec with no software encoder here.
    VideoCodec(String),
    /// An audio codec with no encoder here.
    AudioCodec(String),
    /// The input's own clock was to be kept, with no time it begins at,
    /// in something that is not a transport stream or a fragmented MP4.
    Clock,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::Container(name) => write!(f, "`{name}` cannot be produced as one stream"),
            Refusal::VideoCodec(name) => write!(f, "there is no encoder for video codec `{name}`"),
            Refusal::AudioCodec(name) => write!(f, "there is no encoder for audio codec `{name}`"),
            Refusal::Clock => write!(
                f,
                "the input's own clock is kept only in a transport stream or a fragmented MP4; \
                 given where the input begins, any container is stamped on the item's clock"
            ),
        }
    }
}

/// The least video is given when a total bitrate leaves less, in kilobits
/// per second.
pub(crate) const VIDEO_FLOOR_KBPS: u32 = 200;
/// How coarsely `mpeg2video` quantizes when no rate is given, on the scale of `-q:v` (2 is finest).
pub(crate) const MPEG2_QUANTIZER: i32 = 6;
/// When a picture a decoder can begin at is forced: every two seconds,
/// which is how long a client that joins a shared stream waits for one.
const KEYFRAMES: &str = "expr:gte(t,n_forced*2)";
/// The same for an output that keeps its input's clock and is not told
/// where on that clock it begins: wherever the input has such a picture.
/// FFmpeg counts an expression's seconds from where a conversion began,
/// so the input's own pictures are then the only ones that are the same
/// for every conversion of it.
const KEYFRAMES_OF_THE_SOURCE: &str = "source";

/// Which pictures are made ones a decoder can begin at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keyframes {
    /// The first in every two seconds, counted from the first picture.
    Counted,
    /// The first in every two seconds of the input's own clock, on
    /// which the first picture is at this many milliseconds.
    Clock {
        /// Where the first picture is on the clock, in milliseconds.
        began_ms: u64,
    },
    /// Wherever the input has one.
    Source,
    /// As [`Keyframes::Clock`], unless the input's picture turns out to
    /// be in the codec asked for: then as [`Keyframes::Source`]. For an
    /// input whose codec nobody said, which what reads it finds out.
    Found {
        /// Where the first picture is on the clock, in milliseconds.
        began_ms: u64,
    },
}

/// When a picture a decoder can begin at is forced.
///
/// An output that keeps its input's clock has them where every other
/// conversion of the same input does. Told the time of its first
/// picture, that is the first picture in every two seconds of the
/// input's own clock. Not told, or when the picture's codec is the
/// input's own, it is wherever the input has one: a stream whose codec
/// is already the one asked for may be handed on untouched to whoever
/// asks for it as it is, and its own keyframes are the only ones a
/// conversion can share with that. Which of the two it is, for an input
/// whose codec nobody said, is for what reads the input to find out. An
/// output that is to share with nothing asks for the clock's
/// (`clock_keyframes`), whatever the input's codec.
pub(crate) fn keyframes_of(spec: &ProcessSpec) -> Keyframes {
    if spec.keep_clock != Some(true) {
        return Keyframes::Counted;
    }
    let asked = output_video_codec(spec);
    match (spec.starts_at_ms, spec.input.video_codec.as_deref()) {
        (Some(began_ms), _) if spec.clock_keyframes => Keyframes::Clock { began_ms },
        (Some(began_ms), Some(input)) if input != asked => Keyframes::Clock { began_ms },
        (Some(began_ms), None) => Keyframes::Found { began_ms },
        _ => Keyframes::Source,
    }
}

/// Whether `spec` is known to be made with its keyframes where the item's
/// clock says. A picture that is handed on has its own.
pub(crate) fn keyed_by_the_clock(spec: &ProcessSpec) -> bool {
    recodes_video(spec) && matches!(keyframes_of(spec), Keyframes::Clock { .. })
}

/// [`keyframes_of`] as `ffmpeg` is told it. An expression's seconds
/// count from the first picture, and are put back on the input's clock
/// by adding that picture's time.
fn keyframes(spec: &ProcessSpec) -> String {
    match keyframes_of(spec) {
        Keyframes::Counted => KEYFRAMES.to_string(),
        Keyframes::Clock { began_ms } => {
            let began = format!("{}.{:03}", began_ms / 1000, began_ms % 1000);
            format!("expr:gte(t+{began},(floor({began}/2)+1+n_forced)*2)")
        }
        // A command is written before anything reads the input.
        Keyframes::Source | Keyframes::Found { .. } => KEYFRAMES_OF_THE_SOURCE.to_string(),
    }
}

/// The filter that deinterlaces on the processor the pictures that say
/// they are two fields; any other passes as it is. One frame out per
/// frame in, so the frame rate is unchanged.
pub(crate) const DEINTERLACE: &str = "bwdif=mode=send_frame:deint=interlaced";

/// The filter that brings a picture within a width and a height, with
/// `scale` the name of the one that scales. It never enlarges, keeps the
/// shape, and lands on even dimensions, which the encoders require.
pub(crate) fn scaled(scale: &str, width: Option<u32>, height: Option<u32>) -> Option<String> {
    match (width, height) {
        (Some(width), Some(height)) => Some(format!(
            "{scale}=w='min(iw,{width})':h='min(ih,{height})':force_original_aspect_ratio=decrease:force_divisible_by=2"
        )),
        (Some(width), None) => Some(format!("{scale}=w='min(iw,{width})':h=-2")),
        (None, Some(height)) => Some(format!("{scale}=w=-2:h='min(ih,{height})'")),
        (None, None) => None,
    }
}

/// What an encoder asks of a picture's sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Sides {
    /// Both are whole multiples of this.
    pub of: u32,
    /// Whether a picture not otherwise made smaller loses what is over at its edges; else it is scaled to fit.
    pub cut: bool,
}

/// What `encoder` asks of a picture's sides. libkvazaar opens for none but multiples of eight. Android's codes in
/// sixteens, and makes up what is short at an end that only a reader of every frame knows of; its pictures are cut,
/// a scale of each being much to ask of a phone. Any other takes even sides, or pads them itself.
pub(crate) fn sides(encoder: &str) -> Sides {
    let (of, cut) = match encoder {
        "libkvazaar" => (8, false),
        name if name.ends_with("_mediacodec") => (16, true),
        _ => (2, true),
    };
    Sides { of, cut }
}

/// A side as the whole multiple of `of` at or under it, and one of them at the least.
pub(crate) fn multiple(side: u32, of: u32) -> u32 {
    (side / of).max(1) * of
}

/// Says the shape of a pixel again in numbers of sixteen bits, which is what a picture's own setup holds; one not
/// said is taken as square.
pub(crate) const SHAPE_SAID: &str = "setsar=sar=sar:max=65535";

/// The filters that bring a picture of `width` by `height` within a width and a height for an encoder that asks
/// `sides` of it. A picture made smaller has each side at or under what `scaled` would make it and never over what is
/// asked, and how wide a pixel is keeps the shape shown. One within them already loses what is over, half from each
/// edge, or is scaled to fit, as `sides` says. `None`: it is as asked already.
#[cfg_attr(
    not(feature = "library"),
    allow(dead_code, reason = "used by the libraries' conversion")
)]
pub(crate) fn fitted_to_multiples(
    scale: &str,
    (width, height): (u32, u32),
    (most_wide, most_high): (Option<u32>, Option<u32>),
    sides: Sides,
) -> Option<String> {
    // `side` as it is when `other` is held to `most`.
    let follows = |side: u32, most: u32, other: u32| {
        let side = u64::from(side) * u64::from(most) / u64::from(other.max(1));
        u32::try_from(side).unwrap_or(u32::MAX)
    };
    let mut fitted = (width, height);
    if let Some(most) = most_wide {
        fitted.0 = fitted.0.min(most);
        fitted.1 = fitted.1.min(follows(height, most, width));
    }
    if let Some(most) = most_high {
        fitted.0 = fitted.0.min(follows(width, most, height));
        fitted.1 = fitted.1.min(most);
    }
    let smaller = fitted != (width, height);
    let fitted = (multiple(fitted.0, sides.of), multiple(fitted.1, sides.of));
    if fitted == (width, height) {
        return None;
    }
    let (wide, high) = fitted;
    Some(match (smaller, sides.cut) {
        (false, true) => format!("crop=w={wide}:h={high}"),
        // Even sides are as they always were: the shape is the scaler's to say.
        _ if sides.of <= 2 => format!("{scale}=w={wide}:h={high}"),
        _ => format!("{scale}=w={wide}:h={high},{SHAPE_SAID}"),
    })
}

/// The filters of a command that do as [`fitted_to_multiples`] does, or [`scaled`] for an encoder that takes even
/// sides, for a picture whose size is not known when the command is made. `fields` is added to the scaler's words.
pub(crate) fn command_scaled(
    scale: &str,
    width: Option<u32>,
    height: Option<u32>,
    sides: Sides,
    fields: &str,
) -> Vec<String> {
    let of = sides.of;
    if of <= 2 {
        let scaled = scaled(scale, width, height).map(|scaled| format!("{scaled}{fields}"));
        return scaled.into_iter().collect();
    }
    if sides.cut && width.is_none() && height.is_none() {
        return vec![format!(
            "crop=w='trunc(iw/{of})*{of}':h='trunc(ih/{of})*{of}'"
        )];
    }
    // Each side is the smallest of what it is, what it is held to, and what follows from the other one's hold.
    let mut wide = "iw".to_string();
    let mut high = "ih".to_string();
    if let Some(width) = width {
        wide = format!("min({wide},{width})");
        high = format!("min({high},ih*{width}/iw)");
    }
    if let Some(height) = height {
        wide = format!("min({wide},iw*{height}/ih)");
        high = format!("min({high},{height})");
    }
    let whole = |side: String| format!("'max({of},trunc({side}/{of})*{of})'");
    vec![
        // A shape not said is square before it is changed.
        SHAPE_SAID.to_string(),
        format!("{scale}=w={}:h={}{fields}", whole(wide), whole(high)),
        SHAPE_SAID.to_string(),
    ]
}

/// The picture made for a stream that has none: its size, and how many
/// of it a second.
pub(crate) const BLANK: (u32, u32, u32) = (1280, 720, 5);

/// Whether what comes out has no picture: it is left out, or there was
/// none and none is made.
pub(crate) fn pictureless(spec: &ProcessSpec) -> bool {
    match spec.video {
        Some(made) => !made,
        None => spec.input.has_video == Some(false),
    }
}

/// Whether a picture is made for a stream that has none.
pub(crate) fn blank(spec: &ProcessSpec) -> bool {
    spec.video == Some(true)
}

/// The processor's encoders of `codec`, the usual first: the others are what a build without the GPL ones has.
pub(crate) fn video_encoders(codec: &str) -> &'static [&'static str] {
    match codec {
        video::H264 => &["libx264", "libopenh264"],
        video::HEVC => &["libx265", "libkvazaar"],
        video::AV1 => &["libsvtav1", "librav1e", "libaom-av1"],
        video::MPEG2 => &["mpeg2video"],
        _ => &[],
    }
}

pub(crate) fn video_encoder(codec: &str) -> Option<&'static str> {
    video_encoders(codec).first().copied()
}

/// The processor's encoder of `codec` among those a build `have`s; the usual one when it has none, or is not said.
pub(crate) fn own_video_encoder(codec: &str, have: &[String]) -> Option<&'static str> {
    let all = video_encoders(codec);
    all.iter()
        .find(|name| have.iter().any(|had| had == *name))
        .or(all.first())
        .copied()
}

/// The system's own encoders of `codec`, by FFmpeg's names for what
/// wraps them, in the order they are tried: Android's, Apple's,
/// Windows' and NVIDIA's. A build of the libraries has the one of the
/// system it was built for, and it opens where that system has the
/// codec.
#[cfg_attr(
    not(feature = "library"),
    allow(dead_code, reason = "used by the libraries' conversion")
)]
pub(crate) fn system_encoders(codec: &str) -> &'static [&'static str] {
    match codec {
        video::H264 => &[
            "h264_mediacodec",
            "h264_videotoolbox",
            "h264_mf",
            "h264_nvenc",
            "h264_qsv",
        ],
        video::HEVC => &[
            "hevc_mediacodec",
            "hevc_videotoolbox",
            "hevc_mf",
            "hevc_nvenc",
            "hevc_qsv",
        ],
        video::AV1 => &["av1_mediacodec", "av1_nvenc", "av1_qsv"],
        _ => &[],
    }
}

/// The system's own decoders of a codec, which is named as FFmpeg
/// names its own decoder of it.
#[cfg_attr(
    not(feature = "library"),
    allow(dead_code, reason = "used by the libraries' conversion")
)]
pub(crate) fn system_decoders(codec: &str) -> &'static [&'static str] {
    match codec {
        "mpeg2video" => &["mpeg2_mediacodec", "mpeg2_cuvid", "mpeg2_qsv"],
        "h264" => &["h264_mediacodec", "h264_cuvid", "h264_qsv"],
        "hevc" => &["hevc_mediacodec", "hevc_cuvid", "hevc_qsv"],
        "av1" => &["av1_mediacodec", "av1_cuvid", "av1_qsv"],
        _ => &[],
    }
}

/// The codec video comes out in when `spec` has it encoded again, or
/// `None` when the video is copied.
pub fn encoded_video_codec(spec: &ProcessSpec) -> Option<String> {
    recodes_video(spec).then(|| output_video_codec(spec))
}

pub(crate) fn audio_encoder(codec: &str) -> Option<&'static str> {
    Some(match codec {
        audio::AAC => "aac",
        audio::AC3 => "ac3",
        audio::EAC3 => "eac3",
        audio::MP2 => "mp2",
        audio::OPUS => "libopus",
        audio::MP3 => "libmp3lame",
        _ => return None,
    })
}

/// The muxer and its options for a container.
fn muxer(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        container::MPEG_TS => &["-f", "mpegts"],
        container::MATROSKA => &["-f", "matroska"],
        container::MP4 => &["-f", "mp4"],
        // Sound alone, as it is streamed.
        container::MP3 => &["-f", "mp3"],
        container::ADTS => &["-f", "adts"],
        _ => return None,
    })
}

/// Whether a container says what its streams are before their first
/// packet: a stream copied into one has to be known that well by then.
fn describes_streams_first(name: &str) -> bool {
    matches!(name, container::MP4 | container::MATROSKA)
}

/// The move for an input already on the told time: its first picture is taken to zero, so that no grid of the
/// encoder's or the muxer's moves it, and put back where it was.
struct Moved {
    /// Added to every time of the input, in microseconds.
    taken_to_zero: i64,
    /// Added to every time of the output, in microseconds.
    put_at: i64,
}

/// The move for a picture shown at `picture` ticks of 90 kHz, as a transport stream says it, in an output whose
/// first picture is at `starts_at_ms`: none unless the input has that time already, within the millisecond it is told
/// in, since the move keeps the input's times and so closes no jump of its clock.
fn moved(picture: u64, starts_at_ms: u64) -> Option<Moved> {
    if picture.abs_diff(starts_at_ms.saturating_mul(90)) >= 90 {
        return None;
    }
    let micros = |ticks: i64| (ticks * 100 + 4).div_euclid(9);
    // FFmpeg reads the last minute before the stream's 33 bits are over as before zero.
    let turn = 1_i64 << 33;
    let ticks = i64::try_from(picture).unwrap_or(0) % turn;
    let read = if ticks + 60 * 90_000 >= turn {
        ticks - turn
    } else {
        ticks
    };
    Some(Moved {
        taken_to_zero: -micros(read),
        put_at: micros(ticks),
    })
}

/// Microseconds as the seconds `ffmpeg` reads.
fn signed_seconds(micros: i64) -> String {
    let sign = if micros < 0 { "-" } else { "" };
    let micros = micros.unsigned_abs();
    format!("{sign}{}.{:06}", micros / 1_000_000, micros % 1_000_000)
}

/// Whether the video has to be decoded and encoded again.
pub(crate) fn recodes_video(spec: &ProcessSpec) -> bool {
    if pictureless(spec) {
        return false;
    }
    blank(spec)
        || spec.video_codec.is_some()
        || spec.max_width.is_some()
        || spec.max_height.is_some()
        || spec.max_bitrate_kbps.is_some()
        || spec.max_fps_milli.is_some()
        || spec.quality.is_some()
        || spec.deinterlace
        || spec.keep_size
}

/// The container the output is in: the one asked for, else the input's,
/// unless the input's holds one kind of sound and nothing else (MP3,
/// AAC as it is streamed) and the output is no longer that: then the
/// one the new sound is streamed in, or a transport stream.
pub(crate) fn output_container(spec: &ProcessSpec) -> String {
    if let Some(asked) = &spec.container {
        return asked.clone();
    }
    let input = spec
        .input
        .container
        .as_deref()
        .unwrap_or(container::MPEG_TS);
    let holds = match input {
        container::MP3 => audio::MP3,
        container::ADTS => audio::AAC,
        _ => return input.to_string(),
    };
    let sound = spec.audio_codec.as_deref().unwrap_or(holds);
    let fits = match (blank(spec), sound) {
        (true, _) => container::MPEG_TS,
        (false, sound) if sound == holds => input,
        (false, audio::MP3) => container::MP3,
        (false, audio::AAC) => container::ADTS,
        (false, _) => container::MPEG_TS,
    };
    fits.to_string()
}

/// The video codec the output has when it is encoded: the one asked for,
/// else the input's when there is an encoder for it, else H.264.
pub(crate) fn output_video_codec(spec: &ProcessSpec) -> String {
    spec.video_codec
        .clone()
        .or_else(|| {
            spec.input
                .video_codec
                .clone()
                .filter(|codec| video_encoder(codec).is_some())
        })
        .unwrap_or_else(|| video::H264.to_string())
}

/// The encoder `settings` has the video of `spec` encoded with: the
/// graphics device's when they name one and there is one for the codec,
/// else the processor's.
pub(crate) fn chosen_video_encoder(
    spec: &ProcessSpec,
    codec: &str,
    settings: &Settings,
) -> Option<(&'static str, bool)> {
    // A picture that is made is made and encoded on the processor: there
    // is nothing in it for a device to be quicker at.
    let device = settings.hardware.as_ref().filter(|_| !blank(spec));
    let on_device = device.and_then(|device| device.api.encoder(codec));
    match on_device {
        Some(encoder) => Some((encoder, true)),
        None => own_video_encoder(codec, &settings.have).map(|encoder| (encoder, false)),
    }
}

/// The encoders a specification needs, by ffmpeg's names: what a build
/// must have to run [`arguments`]' command.
pub fn encoders(spec: &ProcessSpec, settings: &Settings) -> Result<Vec<&'static str>, Refusal> {
    let mut needed = Vec::new();
    if recodes_video(spec) {
        let codec = output_video_codec(spec);
        let chosen = chosen_video_encoder(spec, &codec, settings);
        needed.push(chosen.ok_or(Refusal::VideoCodec(codec))?.0);
    }
    if let Some(codec) = &spec.audio_codec {
        needed.push(audio_encoder(codec).ok_or_else(|| Refusal::AudioCodec(codec.clone()))?);
    }
    Ok(needed)
}

/// Pictures looked at to know their rate where the input comes as it is made. FFmpeg's own twenty are most of a
/// second of it.
pub(crate) const RATE_PICTURES: &str = "8";

/// The frame threads the picture's decoder of a live input asks for: each holds a picture back, so as few as still
/// decode well above real time. More than 1920x1088, or a size not said, wants more. Never more than the machine has.
pub(crate) fn live_threads(width: Option<u32>, height: Option<u32>) -> usize {
    let small = width
        .zip(height)
        .is_some_and(|(width, height)| u64::from(width) * u64::from(height) <= 1920 * 1088);
    let wanted = if small { 2 } else { 8 };
    std::thread::available_parallelism().map_or(wanted, |cores| wanted.min(cores.get()))
}

/// The arguments that make `ffmpeg` perform `spec`, reading standard input
/// and writing standard output.
pub fn arguments(spec: &ProcessSpec, settings: &Settings) -> Result<Vec<String>, Refusal> {
    arguments_at(spec, settings, None)
}

/// [`arguments`] for an input whose first picture (its first sound, with no picture) was read to be shown at
/// `picture` ticks of 90 kHz on its own clock. It says anything only where the output keeps a clock it is told.
pub(crate) fn arguments_at(
    spec: &ProcessSpec,
    settings: &Settings,
    picture: Option<u64>,
) -> Result<Vec<String>, Refusal> {
    let rebased = picture
        .zip(spec.starts_at_ms)
        .filter(|_| spec.keep_clock == Some(true))
        .and_then(|(picture, starts)| moved(picture, starts));
    let mut args: Vec<String> = Vec::new();
    let mut push = |words: &[&str]| args.extend(words.iter().map(|word| word.to_string()));

    // Broadcast streams arrive with errors and without a clean start:
    // drop what is corrupt and make up the timestamps that are missing.
    push(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-fflags",
        "+genpts+discardcorrupt",
    ]);
    let recoded = match encoded_video_codec(spec) {
        Some(codec) => {
            Some(chosen_video_encoder(spec, &codec, settings).ok_or(Refusal::VideoCodec(codec))?)
        }
        None => None,
    };
    let container = output_container(spec);
    // Two seconds of looking at the input, not the default five: this is
    // the wait before the first output byte. Video copied into a container
    // that describes it first may need longer, to a keyframe, which says
    // its size.
    let copied_whole = recoded.is_none() && describes_streams_first(&container);
    let look = if copied_whole { "6000000" } else { "2000000" };
    push(&["-analyzeduration", look, "-probesize", look]);
    // AAC as it is broadcast and streamed carries its description in
    // every frame, where MP4 and Matroska want it once, up front. Copied
    // into MP4 it is moved there; Matroska writes its header before the
    // first frame has given it up, so there the sound is encoded again.
    let framed = spec.input.audio_codec.as_deref() == Some(audio::AAC)
        && !describes_streams_first(spec.input.container.as_deref().unwrap_or_default());
    let again = (framed && container == container::MATROSKA).then_some(audio::AAC);
    // An input that comes as it is made is not waited for longer than it takes to know it, and its decoders hold
    // little back. The program waits out the whole look at a transport stream, for programs that may yet be named,
    // unless told not to scan for them.
    if !spec.whole {
        if spec.input.container.as_deref() == Some(container::MPEG_TS) {
            push(&["-scan_all_pmts", "0"]);
        }
        push(&["-fpsprobesize", RATE_PICTURES]);
        if recoded.is_some() && !blank(spec) {
            let threads = live_threads(spec.input.width, spec.input.height);
            push(&["-threads:v", &threads.to_string()]);
        }
        if spec.audio_codec.is_some() || again.is_some() {
            push(&["-threads:a", "1"]);
        }
    }
    let on_device = settings
        .hardware
        .as_ref()
        .filter(|_| matches!(recoded, Some((_, true))));
    if let Some(hardware) = on_device {
        // Decoded on the device where it can be, and kept there for the
        // filters and the encoder where the API can. A codec the device
        // cannot decode is decoded on the processor and uploaded.
        let words = hardware.input_arguments();
        push(&words.iter().map(String::as_str).collect::<Vec<_>>());
    }
    if let Some(rebased) = &rebased {
        push(&[
            "-copyts",
            "-itsoffset",
            &signed_seconds(rebased.taken_to_zero),
        ]);
    }
    if spec.input.container.as_deref() == Some(container::MPEG_TS) {
        push(&["-f", "mpegts"]);
    }
    push(&["-i", "pipe:0"]);
    if blank(spec) {
        // The picture a stream with none is given, and the stream's sound.
        let (width, height, rate) = BLANK;
        let made = format!("color=c=black:s={width}x{height}:r={rate}");
        push(&["-f", "lavfi", "-i", &made]);
        // A picture that is made goes on for ever: the output is over
        // when the sound is.
        push(&[
            "-map",
            "1:v:0",
            "-map",
            &format!("0:a:{}?", spec.sound_track),
            "-shortest",
        ]);
    } else if pictureless(spec) {
        push(&["-map", &format!("0:a:{}", spec.sound_track)]);
    } else {
        // The picture and the sound asked for, the first of each when
        // none was, either of which may be absent; or every audio
        // stream, into a transport stream, which carries each with its
        // language. Anything else written here is read by players that
        // take one sound. A track asked for by number has to be there.
        let every = spec.every_sound.unwrap_or(settings.every_sound);
        let track = |kind: &str, number: u32| match number {
            0 => format!("0:{kind}:0?"),
            number => format!("0:{kind}:{number}"),
        };
        let sound = match every && container == container::MPEG_TS {
            true => "0:a?".to_string(),
            false => track("a", spec.sound_track),
        };
        push(&["-map", &track("v", spec.picture_track), "-map", &sound]);
    }

    if let Some((encoder, hardware)) = recoded {
        let mut filters: Vec<String> = Vec::new();
        // On a device, frames decoded there pass and frames decoded on
        // the processor are uploaded; every filter after is the device's.
        let device = settings.hardware.as_ref().filter(|_| hardware);
        match device {
            Some(device) => {
                filters.extend(device.filters(spec.deinterlace, spec.max_width, spec.max_height))
            }
            None => {
                if spec.deinterlace {
                    filters.push(DEINTERLACE.to_string());
                }
                // Each of a picture's two fields by itself, where it says it has them.
                let fields = if spec.keep_fields { ":interl=-1" } else { "" };
                filters.extend(command_scaled(
                    "scale",
                    spec.max_width,
                    spec.max_height,
                    sides(encoder),
                    fields,
                ));
            }
        }
        if !filters.is_empty() {
            push(&["-vf", &filters.join(",")]);
        }

        push(&["-c:v", encoder]);
        // These mark every picture as two fields, so not for an input said to have none; the order of the fields is
        // the pictures' own, and no other encoder here codes them.
        if spec.keep_fields
            && spec.input.interlaced != Some(false)
            && matches!(encoder, "libx264" | "mpeg2video")
        {
            push(&["-flags:v", "+ildct+ilme"]);
        }
        match encoder {
            "libx264" | "libx265" => {
                push(&["-preset", &settings.preset]);
                // Shown in the order they are coded, looked ahead at or not.
                push(match spec.whole {
                    true => &["-bf", "0"],
                    false => &["-tune", "zerolatency"],
                });
                if encoder == "libx264" {
                    push(&["-pix_fmt", "yuv420p"]);
                }
            }
            // It drops pictures to keep to its rate unless told not to.
            "libopenh264" => push(&["-allow_skip_frames", "0", "-pix_fmt", "yuv420p"]),
            // The fastest presets of SVT-AV1; real time needs them.
            "libsvtav1" => push(&["-preset", "10"]),
            _ => {}
        }
        if let Some(device) = device {
            let words = device.encoder_arguments();
            push(&words.iter().map(String::as_str).collect::<Vec<_>>());
        }
        if let Some(quality) = spec.quality.filter(|_| device.is_none()) {
            push(
                &constant_quality(encoder, quality)
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
            );
        } else if encoder == "mpeg2video" && spec.max_bitrate_kbps.is_none() {
            // Left to itself it aims at 200 kbit/s for a picture of any size, and the size is not known here.
            push(&["-q:v", &MPEG2_QUANTIZER.to_string()]);
        }
        push(&["-force_key_frames", &keyframes(spec)]);
        if spec.keep_clock == Some(true) {
            // And nowhere the encoder would add one of its own, where
            // the picture changes: a smaller size of the same picture
            // need not see the change at the same frame.
            push(&["-sc_threshold", "0"]);
        }
        if let Some(total) = spec.max_bitrate_kbps {
            let video = total
                .saturating_sub(settings.audio_kbps)
                .max(VIDEO_FLOOR_KBPS);
            push(&[
                "-b:v",
                &format!("{video}k"),
                "-maxrate",
                &format!("{video}k"),
            ]);
            push(&["-bufsize", &format!("{}k", video * 2)]);
        }
        if let Some(limit) = spec.max_fps_milli {
            push(&["-fpsmax", &frames_per_second(limit)]);
        } else if rebased.is_some() && encoder != "mpeg2video" {
            // Else pictures that come unevenly are put a whole picture apart. MPEG-2 takes only its own rates.
            push(&["-enc_time_base:v", "1/90000"]);
        }
    } else if !pictureless(spec) {
        push(&["-c:v", "copy"]);
    }

    let moved = spec.audio_codec.is_none() && framed && container == container::MP4;
    match spec.audio_codec.as_deref().or(again) {
        Some(codec) => {
            let encoder =
                audio_encoder(codec).ok_or_else(|| Refusal::AudioCodec(codec.to_string()))?;
            // Broadcast surround comes with its side channels named as
            // such, which AAC can only write as a layout of its own that
            // many decoders refuse. Naming them as the usual surround
            // costs nothing and is a layout every decoder knows.
            push(&["-af", &sound_format(spec)]);
            push(&[
                "-c:a",
                encoder,
                "-b:a",
                &format!("{}k", settings.audio_kbps),
            ]);
        }
        None => {
            push(&["-c:a", "copy"]);
            if moved {
                push(&["-bsf:a", "aac_adtstoasc"]);
            }
        }
    }

    let kept = spec.keep_clock == Some(true);
    match (kept, spec.starts_at_ms) {
        (false, _) => {}
        // Told where the input begins on the item's clock, whatever the
        // input's own times are. Where its first picture was read to be on
        // that time already, it stays there; else FFmpeg counts the input
        // from its earliest track, and that is put there. So a Matroska or
        // MP4 input, whose times began again at the cut, comes out on the
        // item's clock in any container.
        (true, Some(began_ms)) => {
            let at = rebased.as_ref().map_or_else(
                || seconds(began_ms),
                |rebased| signed_seconds(rebased.put_at),
            );
            push(&["-output_ts_offset", &at]);
            match container.as_str() {
                container::MPEG_TS => push(&["-muxdelay", "0", "-muxpreload", "0"]),
                container::MP4 => push(&["-avoid_negative_ts", "disabled"]),
                _ => {}
            }
        }
        // The input's times as they are. A transport stream carries any
        // clock once nothing is added on the way out. A fragmented MP4
        // counts from its first frame unless told it does not begin at
        // the beginning. Its times have no sign, so the one time that is
        // before zero is moved, and everything with it: what an encoder
        // of sound needs before the sound begins, when the input's clock
        // begins at zero. Nothing else written here is cut into pieces
        // that have to agree with another's.
        (true, None) => match container.as_str() {
            container::MPEG_TS => push(&["-copyts", "-muxdelay", "0", "-muxpreload", "0"]),
            container::MP4 => push(&["-copyts", "-avoid_negative_ts", "make_non_negative"]),
            _ => return Err(Refusal::Clock),
        },
    }
    push(muxer(&container).ok_or_else(|| Refusal::Container(container.clone()))?);
    // One of several sounds that goes quiet or away holds the others back this long, in microseconds, and not the
    // muxer's ten seconds.
    let every = spec.every_sound.unwrap_or(settings.every_sound);
    if every && container == container::MPEG_TS && !blank(spec) && !pictureless(spec) {
        push(&["-max_interleave_delta", "2000000"]);
    }
    if container == container::MP4 {
        // Fragmented, since a plain MP4 needs to seek back to its start.
        // What says what the streams are is written first: at once when
        // every stream is encoded, and after the first fragment's frames
        // when one is handed on. A sound's description is then still being
        // moved out of them, or, for AC-3, read off the first; and a
        // picture sent out of order is shown late unless the muxer has seen
        // it before it says where the track begins.
        let copied = recoded.is_none() && !pictureless(spec);
        let handed_on = copied || moved || spec.audio_codec.is_none();
        let described = if handed_on {
            "delay_moov"
        } else {
            "empty_moov"
        };
        let begun = if kept { "+frag_discont" } else { "" };
        push(&[
            "-movflags",
            &format!("frag_keyframe+{described}+default_base_moof{begun}"),
        ]);
        // Fragments are cut at keyframes of a picture: with none, by
        // time, and by time as well when shorter ones are asked for.
        let by_time = match (spec.fragment_ms.filter(|ms| *ms > 0), pictureless(spec)) {
            (Some(ms), true) => Some(u64::from(ms.min(1000)) * 1000),
            (Some(ms), false) => Some(u64::from(ms) * 1000),
            (None, true) => Some(1_000_000),
            (None, false) => None,
        };
        if let Some(microseconds) = by_time {
            push(&["-frag_duration", &microseconds.to_string()]);
        }
    }
    push(&["pipe:1"]);
    Ok(args)
}

/// Milliseconds as the seconds ffmpeg takes: `51673.002`.
fn seconds(ms: u64) -> String {
    format!("{}.{:03}", ms / 1000, ms % 1000)
}

/// The channel layouts and sample rates sound is brought to. Surround
/// named as broadcast is renamed the usual layout every decoder knows.
/// Mixed down to stereo, FFmpeg's resampler mixes by ITU-R BS.775: the
/// centre and surrounds at -3 dB, the low frequencies left out, the whole
/// kept from clipping.
pub(crate) fn sound_format(spec: &ProcessSpec) -> String {
    const LAYOUTS: [(&str, u32); 4] = [("7.1", 8), ("5.1", 6), ("stereo", 2), ("mono", 1)];
    const RATES: [u32; 6] = [48_000, 44_100, 32_000, 24_000, 22_050, 16_000];
    let most = match spec.stereo {
        true => 2,
        false => spec.max_channels.unwrap_or(u32::MAX).max(1),
    };
    let layouts: Vec<&str> = LAYOUTS
        .iter()
        .filter(|(_, channels)| *channels <= most)
        .map(|(name, _)| *name)
        .collect();
    let mut format = format!("aformat=channel_layouts={}", layouts.join("|"));
    if let Some(highest) = spec.max_sample_rate {
        let rates: Vec<String> = RATES
            .iter()
            .filter(|rate| **rate <= highest.max(RATES[5]))
            .map(u32::to_string)
            .collect();
        format.push_str(&format!(":sample_rates={}", rates.join("|")));
    }
    format
}

/// What holds `encoder` to a constant quality of `quality`, from 1 to
/// 100, on its own scale: 100 is the best it makes in reason, 1 the least.
fn constant_quality(encoder: &str, quality: u32) -> Vec<String> {
    let below = 100 - quality.clamp(1, 100);
    let (option, best, worst) = match encoder {
        "libx264" | "libx265" => ("-crf", 18, 51),
        "libsvtav1" => ("-crf", 20, 63),
        "mpeg2video" => ("-q:v", 2, 31),
        _ => return Vec::new(),
    };
    let value = best + (below * (worst - best) + 49) / 99;
    vec![option.to_string(), value.to_string()]
}

/// Thousandths of a frame per second as ffmpeg takes a rate: `29.97`.
fn frames_per_second(milli: u32) -> String {
    let (whole, thousandths) = (milli / 1000, milli % 1000);
    if thousandths == 0 {
        whole.to_string()
    } else {
        format!("{whole}.{thousandths:03}")
            .trim_end_matches('0')
            .to_string()
    }
}

/// What the output of `spec` is.
pub fn output_info(spec: &ProcessSpec) -> StreamInfo {
    let recoded = recodes_video(spec);
    let limited = |limit: Option<u32>, actual: Option<u32>| match (limit, actual) {
        (Some(limit), Some(actual)) => Some(actual.min(limit)),
        // A limit on an unknown size leaves the size unknown.
        (Some(_), None) => None,
        (None, actual) => actual,
    };
    let (blank_width, blank_height, _) = BLANK;
    let made = blank(spec);
    let (width, height) = match made {
        true => (Some(blank_width), Some(blank_height)),
        false => (spec.input.width, spec.input.height),
    };
    if pictureless(spec) {
        // Sound alone: nothing about a picture is true of it.
        return StreamInfo {
            container: Some(output_container(spec)),
            audio_codec: spec
                .audio_codec
                .clone()
                .or_else(|| spec.input.audio_codec.clone()),
            has_video: Some(false),
            ..StreamInfo::default()
        };
    }
    StreamInfo {
        container: Some(output_container(spec)),
        video_codec: if recoded {
            Some(output_video_codec(spec))
        } else {
            spec.input.video_codec.clone()
        },
        audio_codec: spec
            .audio_codec
            .clone()
            .or_else(|| spec.input.audio_codec.clone()),
        width: limited(spec.max_width, width),
        height: limited(spec.max_height, height),
        bitrate_kbps: limited(spec.max_bitrate_kbps, spec.input.bitrate_kbps),
        fps_milli: limited(spec.max_fps_milli, spec.input.fps_milli),
        interlaced: if spec.deinterlace || made {
            Some(false)
        } else {
            spec.input.interlaced
        },
        has_video: if made {
            Some(true)
        } else {
            spec.input.has_video
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_for_an_encoder_that_takes_whole_multiples_is_brought_to_them() {
        let androids = sides("h264_mediacodec");
        let fitted = |size, most| fitted_to_multiples("scale", size, most, androids);
        // Within what is asked for, or nothing asked: what is over is
        // cut off, and a picture that is multiples already is left.
        assert_eq!(
            fitted((1920, 1080), (None, None)).as_deref(),
            Some("crop=w=1920:h=1072")
        );
        assert_eq!(
            fitted((1920, 1080), (None, Some(1080))).as_deref(),
            Some("crop=w=1920:h=1072")
        );
        assert_eq!(fitted((1280, 720), (None, None)), None);
        assert_eq!(fitted((704, 480), (Some(1280), Some(720))), None);
        // Made smaller, it is made the multiples at or under, never over what
        // is asked.
        let made = |size, most| {
            let filter = fitted(size, most).expect("made smaller");
            filter
                .strip_suffix(&format!(",{SHAPE_SAID}"))
                .expect("shaped")
                .to_string()
        };
        assert_eq!(made((1920, 1080), (None, Some(540))), "scale=w=960:h=528");
        assert_eq!(
            made((1920, 1080), (Some(1280), Some(720))),
            "scale=w=1280:h=720"
        );
        assert_eq!(made((1920, 1080), (Some(1280), None)), "scale=w=1280:h=720");
        assert_eq!(made((1920, 1080), (None, Some(360))), "scale=w=640:h=352");
        assert_eq!(made((720, 480), (None, Some(360))), "scale=w=528:h=352");
        // A picture however small is one multiple each way.
        assert_eq!(made((320, 240), (None, Some(4))), "scale=w=16:h=16");
    }

    #[test]
    fn sides_are_multiples_of_eight_for_libkvazaar_and_even_for_the_others() {
        for encoder in [
            "libx264",
            "libx265",
            "libsvtav1",
            "librav1e",
            "libaom-av1",
            "mpeg2video",
            "hevc_nvenc",
            "hevc_qsv",
            "hevc_vaapi",
            "hevc_mf",
        ] {
            assert_eq!(sides(encoder), Sides { of: 2, cut: true }, "{encoder}");
        }
        assert_eq!(sides("libkvazaar"), Sides { of: 8, cut: false });

        let fitted = |size, most| fitted_to_multiples("scale", size, most, sides("libkvazaar"));
        let scale = |wide: u32, high: u32| Some(format!("scale=w={wide}:h={high},{SHAPE_SAID}"));
        // Not otherwise scaled, it is scaled to fit, and a picture that fits is left.
        assert_eq!(fitted((854, 480), (None, None)), scale(848, 480));
        assert_eq!(fitted((294, 240), (None, None)), scale(288, 240));
        assert_eq!(fitted((854, 480), (Some(1280), Some(720))), scale(848, 480));
        assert_eq!(fitted((1920, 1080), (None, None)), None);
        assert_eq!(fitted((720, 576), (None, None)), None);
        // Made smaller: at or under what was asked, each way.
        assert_eq!(fitted((854, 480), (None, Some(240))), scale(424, 240));
        assert_eq!(fitted((1920, 1080), (None, Some(240))), scale(424, 240));
        assert_eq!(fitted((720, 480), (None, Some(240))), scale(360, 240));
        assert_eq!(
            fitted((1920, 1080), (Some(854), Some(480))),
            scale(848, 480)
        );
        assert_eq!(fitted((1920, 1080), (Some(426), None)), scale(424, 232));
    }

    #[test]
    fn a_command_for_libkvazaar_brings_a_picture_to_multiples_of_eight() {
        let words = |width, height, encoder, fields| {
            command_scaled("scale", width, height, sides(encoder), fields).join(",")
        };
        let kvazaar = |width, height| words(width, height, "libkvazaar", "");
        let within = |scale: &str| format!("{SHAPE_SAID},{scale},{SHAPE_SAID}");
        assert_eq!(
            kvazaar(None, None),
            within("scale=w='max(8,trunc(iw/8)*8)':h='max(8,trunc(ih/8)*8)'")
        );
        assert_eq!(
            kvazaar(None, Some(240)),
            within(
                "scale=w='max(8,trunc(min(iw,iw*240/ih)/8)*8)':h='max(8,trunc(min(ih,240)/8)*8)'"
            )
        );
        assert_eq!(
            kvazaar(Some(426), None),
            within(
                "scale=w='max(8,trunc(min(iw,426)/8)*8)':h='max(8,trunc(min(ih,ih*426/iw)/8)*8)'"
            )
        );
        assert_eq!(
            kvazaar(Some(1280), Some(720)),
            within(
                "scale=w='max(8,trunc(min(min(iw,1280),iw*720/ih)/8)*8)':\
                 h='max(8,trunc(min(min(ih,ih*1280/iw),720)/8)*8)'"
            )
        );
        // An encoder of even sides is told what it was: nothing where nothing is scaled.
        assert_eq!(words(None, None, "libx265", ""), "");
        assert_eq!(
            words(None, Some(240), "libx265", ":interl=-1"),
            "scale=w=-2:h='min(ih,240)':interl=-1"
        );
        assert_eq!(
            words(None, None, "h264_mediacodec", ""),
            "crop=w='trunc(iw/16)*16':h='trunc(ih/16)*16'"
        );
    }

    fn broadcast() -> StreamInfo {
        StreamInfo {
            container: Some(container::MPEG_TS.to_string()),
            video_codec: Some(video::MPEG2.to_string()),
            audio_codec: Some(audio::AC3.to_string()),
            width: Some(1920),
            height: Some(1080),
            interlaced: Some(true),
            ..StreamInfo::default()
        }
    }

    fn spec() -> ProcessSpec {
        ProcessSpec {
            input: broadcast(),
            ..ProcessSpec::default()
        }
    }

    fn words(spec: &ProcessSpec) -> String {
        arguments(spec, &Settings::default())
            .expect("a command")
            .join(" ")
    }

    /// The command without what it says only of a live input.
    fn line(spec: &ProcessSpec) -> String {
        let threads = live_threads(spec.input.width, spec.input.height);
        words(spec)
            .replace("-scan_all_pmts 0 ", "")
            .replace(&format!("-fpsprobesize {RATE_PICTURES} "), "")
            .replace(&format!("-threads:v {threads} "), "")
            .replace("-threads:a 1 ", "")
    }

    #[test]
    fn a_live_input_is_not_looked_at_longer_than_it_takes_to_know_it() {
        // Copied, so that what is looked for longer is here too.
        let live = ProcessSpec {
            container: Some(container::MP4.to_string()),
            ..spec()
        };
        let said = words(&live);
        assert!(
            said.contains(" -probesize 6000000 -scan_all_pmts 0 -fpsprobesize 8 "),
            "{said}"
        );
        // An option of the transport stream reader's: any other input would be refused it.
        let other = words(&ProcessSpec {
            input: StreamInfo {
                container: Some(container::MATROSKA.to_string()),
                ..spec().input
            },
            ..live.clone()
        });
        assert!(!other.contains("-scan_all_pmts"), "{other}");
        assert!(other.contains(" -fpsprobesize 8 "), "{other}");
        // All there: nothing is waited for, and the program looks as it does.
        let whole = words(&ProcessSpec {
            whole: true,
            ..live
        });
        assert!(!whole.contains("-scan_all_pmts"), "{whole}");
        assert!(!whole.contains("-fpsprobesize"), "{whole}");
    }

    #[test]
    fn only_a_live_input_s_decoders_are_asked_for_few_threads() {
        let sized = |size: Option<(u32, u32)>| ProcessSpec {
            video_codec: Some(video::H264.to_string()),
            audio_codec: Some(audio::AAC.to_string()),
            input: StreamInfo {
                width: size.map(|(width, _)| width),
                height: size.map(|(_, height)| height),
                ..spec().input
            },
            ..spec()
        };
        let cores = std::thread::available_parallelism().map_or(8, |cores| cores.get());
        for (size, threads) in [
            (Some((1280, 720)), 2),
            (Some((1920, 1088)), 2),
            (Some((3840, 2160)), 8),
            (None, 8),
        ] {
            let live = words(&sized(size));
            let (input, output) = live.split_once(" -i pipe:0 ").expect("an input");
            let asked = format!(" -threads:v {} -threads:a 1 ", threads.min(cores));
            assert!(input.contains(&asked), "{size:?}: {live}");
            assert!(!output.contains("-threads"), "{live}");
            // All there: what the program takes by itself, as ever.
            let whole = words(&ProcessSpec {
                whole: true,
                ..sized(size)
            });
            assert!(!whole.contains("-threads"), "{whole}");
        }
        // Nothing decoded, nothing said.
        let copied = words(&ProcessSpec {
            container: Some(container::MATROSKA.to_string()),
            ..spec()
        });
        assert!(!copied.contains("-threads"), "{copied}");
    }

    const INPUT: &str = "-hide_banner -loglevel error -fflags +genpts+discardcorrupt \
        -analyzeduration 2000000 -probesize 2000000 -f mpegts -i pipe:0 -map 0:v:0? -map 0:a:0?";

    #[test]
    fn a_change_of_container_alone_copies_both_streams() {
        let remux = ProcessSpec {
            container: Some(container::MATROSKA.to_string()),
            ..spec()
        };
        // Looked at for longer: its video is copied into a container
        // that has to say what it is first.
        let looked = INPUT.replace("2000000", "6000000");
        assert_eq!(
            line(&remux),
            format!("{looked} -c:v copy -c:a copy -f matroska pipe:1")
        );

        // What a browser is given of a stream that is already H.264 and
        // AAC: both copied, the audio's description moved to the front.
        let browser = ProcessSpec {
            container: Some(container::MP4.to_string()),
            input: StreamInfo {
                video_codec: Some(video::H264.to_string()),
                audio_codec: Some(audio::AAC.to_string()),
                ..spec().input
            },
            ..spec()
        };
        assert_eq!(
            line(&browser),
            format!(
                "{looked} -c:v copy -c:a copy -bsf:a aac_adtstoasc -f mp4 \
                 -movflags frag_keyframe+delay_moov+default_base_moof pipe:1"
            )
        );
        // Matroska cannot be given the description late: encoded again.
        let matroska = ProcessSpec {
            container: Some(container::MATROSKA.to_string()),
            ..browser.clone()
        };
        assert!(
            line(&matroska).ends_with(
                "-c:v copy -af aformat=channel_layouts=7.1|5.1|stereo|mono -c:a aac -b:a 160k \
                 -f matroska pipe:1"
            ),
            "{}",
            line(&matroska)
        );
        // Into a transport stream it stays as it is.
        let same = ProcessSpec {
            container: None,
            ..browser.clone()
        };
        assert!(!line(&same).contains("-bsf:a"));
        assert_eq!(encoders(&remux, &Settings::default()), Ok(vec![]));
        let out = output_info(&remux);
        assert_eq!(out.container.as_deref(), Some(container::MATROSKA));
        assert_eq!(out.video_codec.as_deref(), Some(video::MPEG2));
    }

    #[test]
    fn a_video_codec_is_encoded_and_the_audio_left_alone() {
        let h264 = ProcessSpec {
            video_codec: Some(video::H264.to_string()),
            ..spec()
        };
        assert_eq!(
            line(&h264),
            format!(
                "{INPUT} -c:v libx264 -preset veryfast -tune zerolatency -pix_fmt yuv420p \
                 -force_key_frames expr:gte(t,n_forced*2) -c:a copy -f mpegts pipe:1"
            )
        );
        assert_eq!(encoders(&h264, &Settings::default()), Ok(vec!["libx264"]));
        // Of an input that is all there, the encoder looks ahead.
        let whole = line(&ProcessSpec {
            whole: true,
            ..h264
        });
        assert!(
            whole.contains(" -preset veryfast -bf 0 -pix_fmt "),
            "{whole}"
        );
    }

    #[test]
    fn limits_become_a_scale_that_never_enlarges_a_rate_cap_and_a_bitrate() {
        let mobile = ProcessSpec {
            video_codec: Some(video::H264.to_string()),
            audio_codec: Some(audio::AAC.to_string()),
            max_width: Some(1280),
            max_height: Some(720),
            max_bitrate_kbps: Some(2160),
            max_fps_milli: Some(29_970),
            deinterlace: true,
            ..spec()
        };
        let line = line(&mobile);
        let expected = [
            "-vf bwdif=mode=send_frame:deint=interlaced,scale=w='min(iw,1280)':h='min(ih,720)':force_original_aspect_ratio=decrease:force_divisible_by=2",
            "-b:v 2000k -maxrate 2000k -bufsize 4000k",
            "-fpsmax 29.97",
            "-af aformat=channel_layouts=7.1|5.1|stereo|mono -c:a aac -b:a 160k",
        ];
        for part in expected {
            assert!(line.contains(part), "{part}\nnot in\n{line}");
        }
        assert_eq!(
            encoders(&mobile, &Settings::default()),
            Ok(vec!["libx264", "aac"])
        );

        let out = output_info(&mobile);
        assert_eq!((out.width, out.height), (Some(1280), Some(720)));
        assert_eq!(out.interlaced, Some(false));
        assert_eq!(out.audio_codec.as_deref(), Some(audio::AAC));
    }

    #[test]
    fn with_a_graphics_device_video_is_decoded_filtered_and_encoded_on_it() {
        let on_device = Settings {
            hardware: Hardware::of("vaapi:/dev/dri/renderD128"),
            ..Settings::default()
        };
        let mobile = ProcessSpec {
            video_codec: Some(video::H264.to_string()),
            audio_codec: Some(audio::AAC.to_string()),
            max_height: Some(720),
            max_bitrate_kbps: Some(2160),
            deinterlace: true,
            ..spec()
        };
        let line = arguments(&mobile, &on_device).expect("a command").join(" ");
        let expected = [
            // The device is set up before the input it decodes.
            "-init_hw_device vaapi=hw:/dev/dri/renderD128 -hwaccel vaapi -hwaccel_device hw \
             -hwaccel_output_format vaapi -filter_hw_device hw -f mpegts -i pipe:0",
            "-vf format=nv12|vaapi,hwupload,deinterlace_vaapi=rate=frame:auto=1,scale_vaapi=w=-2:h='min(ih,720)':format=nv12",
            "-c:v h264_vaapi -force_key_frames",
            "-b:v 2000k -maxrate 2000k -bufsize 4000k",
            "-af aformat=channel_layouts=7.1|5.1|stereo|mono -c:a aac -b:a 160k",
        ];
        for part in expected {
            assert!(line.contains(part), "{part}\nnot in\n{line}");
        }
        // Nothing of the processor's encoder is left.
        assert!(
            !line.contains("libx264") && !line.contains("-preset"),
            "{line}"
        );
        assert_eq!(encoders(&mobile, &on_device), Ok(vec!["h264_vaapi", "aac"]));
        // On NVIDIA's, the same: frames stay there, and the encoder has no
        // preset of the processor's and no constant quality.
        let nvidia = Settings {
            hardware: Hardware::of("cuda:0"),
            ..Settings::default()
        };
        let finer = ProcessSpec {
            quality: Some(80),
            ..mobile.clone()
        };
        let line = arguments(&finer, &nvidia).expect("a command").join(" ");
        assert!(line.contains("-hwaccel_output_format cuda"), "{line}");
        assert!(
            line.contains("-c:v h264_nvenc -preset p4 -tune ll -force_key_frames"),
            "{line}"
        );
        assert!(!line.contains("-crf"), "{line}");
        // On the processor a quality is a constant rate factor.
        let line = arguments(&finer, &Settings::default())
            .expect("a command")
            .join(" ");
        assert!(line.contains("-pix_fmt yuv420p -crf 25 "), "{line}");

        // Video that is copied never touches the device.
        let audio_only = ProcessSpec {
            audio_codec: Some(audio::AAC.to_string()),
            ..spec()
        };
        let line = arguments(&audio_only, &on_device)
            .expect("a command")
            .join(" ");
        assert!(
            !line.contains("vaapi") && line.contains("-c:v copy"),
            "{line}"
        );
    }

    #[test]
    fn a_limit_with_no_codec_named_keeps_the_inputs_codec() {
        let smaller = ProcessSpec {
            max_height: Some(480),
            ..spec()
        };
        let line = line(&smaller);
        assert!(
            line.contains("-vf scale=w=-2:h='min(ih,480)' -c:v mpeg2video"),
            "{line}"
        );

        // An input codec nothing here can encode falls back to H.264.
        let unknown = ProcessSpec {
            input: StreamInfo {
                video_codec: Some("vvc".to_string()),
                ..broadcast()
            },
            max_width: Some(640),
            ..ProcessSpec::default()
        };
        assert_eq!(
            encoders(&unknown, &Settings::default()),
            Ok(vec!["libx264"])
        );
        assert_eq!(
            output_info(&unknown).video_codec.as_deref(),
            Some(video::H264)
        );
    }

    #[test]
    fn a_total_bitrate_below_the_audios_still_leaves_video_a_floor() {
        let tiny = ProcessSpec {
            max_bitrate_kbps: Some(100),
            ..spec()
        };
        assert!(line(&tiny).contains("-b:v 200k -maxrate 200k -bufsize 400k"));
    }

    #[test]
    fn what_cannot_be_produced_is_refused_by_name() {
        let refused = |spec: ProcessSpec| {
            arguments(&spec, &Settings::default())
                .expect_err("refused")
                .to_string()
        };
        let hls = ProcessSpec {
            container: Some(container::HLS.to_string()),
            ..spec()
        };
        assert_eq!(refused(hls), "`hls` cannot be produced as one stream");
        let vvc = ProcessSpec {
            video_codec: Some("vvc".to_string()),
            ..spec()
        };
        assert_eq!(refused(vvc), "there is no encoder for video codec `vvc`");
        let ac4 = ProcessSpec {
            audio_codec: Some(audio::AC4.to_string()),
            ..spec()
        };
        assert_eq!(
            refused(ac4.clone()),
            "there is no encoder for audio codec `ac4`"
        );
        assert_eq!(
            encoders(&ac4, &Settings::default()),
            Err(Refusal::AudioCodec("ac4".to_string()))
        );
    }

    #[test]
    fn a_rate_is_written_the_way_ffmpeg_reads_it() {
        assert_eq!(frames_per_second(30_000), "30");
        assert_eq!(frames_per_second(29_970), "29.97");
        assert_eq!(frames_per_second(23_976), "23.976");
        assert_eq!(frames_per_second(500), "0.5");
    }

    fn station() -> ProcessSpec {
        ProcessSpec {
            input: StreamInfo {
                container: Some(container::MP3.to_string()),
                audio_codec: Some(audio::MP3.to_string()),
                has_video: Some(false),
                ..StreamInfo::default()
            },
            ..ProcessSpec::default()
        }
    }

    #[test]
    fn the_inputs_clock_is_kept_in_a_transport_stream_and_nowhere_else() {
        let kept = ProcessSpec {
            video_codec: Some(video::H264.to_string()),
            max_height: Some(480),
            keep_clock: Some(true),
            ..spec()
        };
        let line = line(&kept);
        assert!(
            line.ends_with("-copyts -muxdelay 0 -muxpreload 0 -f mpegts pipe:1"),
            "{line}"
        );
        // Its keyframes are the input's: the same pictures for every
        // conversion of it, whenever each began.
        assert!(
            line.contains("-force_key_frames source -sc_threshold 0 "),
            "{line}"
        );
        // Every sound track is kept when that is set, in a transport
        // stream and nowhere else.
        let every = Settings {
            every_sound: true,
            ..Settings::default()
        };
        let all = arguments(&kept, &every).expect("a command").join(" ");
        assert!(all.contains(" -map 0:v:0? -map 0:a? "), "{all}");
        let in_mp4 = ProcessSpec {
            container: Some(container::MP4.to_string()),
            keep_clock: None,
            ..kept.clone()
        };
        let one = arguments(&in_mp4, &every).expect("a command").join(" ");
        assert!(one.contains(" -map 0:v:0? -map 0:a:0? "), "{one}");
        // Told when its first picture is, they are every two seconds of
        // the input's clock: the next after 51673.002 is at 51674.
        let told = ProcessSpec {
            starts_at_ms: Some(51_673_002),
            ..kept.clone()
        };
        let on_the_clock = self::line(&told);
        assert!(
            on_the_clock.contains(
                "-force_key_frames expr:gte(t+51673.002,(floor(51673.002/2)+1+n_forced)*2) \
                 -sc_threshold 0 "
            ),
            "{on_the_clock}"
        );
        assert!(keyed_by_the_clock(&told) && !keyed_by_the_clock(&kept));
        // In the codec it is asked for in they are its own, unless the
        // clock's are asked for; and a picture that is handed on is not
        // one that was given any.
        let by_word = ProcessSpec {
            input: StreamInfo {
                video_codec: Some(video::H264.to_string()),
                ..broadcast()
            },
            clock_keyframes: true,
            ..told.clone()
        };
        let own = ProcessSpec {
            clock_keyframes: false,
            ..by_word.clone()
        };
        assert!(self::line(&own).contains("-force_key_frames source "));
        assert!(self::line(&by_word).contains("-force_key_frames expr:gte(t+51673.002,"));
        assert!(keyed_by_the_clock(&by_word) && !keyed_by_the_clock(&own));
        for changed in [
            // Handed on; begun nobody knows where; on no clock.
            ProcessSpec {
                video_codec: None,
                max_height: None,
                ..by_word.clone()
            },
            ProcessSpec {
                starts_at_ms: None,
                ..by_word.clone()
            },
            ProcessSpec {
                keep_clock: None,
                ..by_word.clone()
            },
        ] {
            assert!(!keyed_by_the_clock(&changed), "{changed:?}");
        }
        // An input whose codec nobody said: what reads it finds out
        // which it is, and a command, written before anything reads,
        // cannot.
        let mut unsaid = told.clone();
        unsaid.input.video_codec = None;
        assert_eq!(
            keyframes_of(&unsaid),
            Keyframes::Found {
                began_ms: 51_673_002
            }
        );
        let unsaid = self::line(&unsaid);
        assert!(unsaid.contains("-force_key_frames source "), "{unsaid}");
        // Unless the picture's codec is the input's own: the stream as
        // it is may be handed on untouched, with the input's keyframes.
        let same = ProcessSpec {
            input: StreamInfo {
                video_codec: Some(video::H264.to_string()),
                ..told.input.clone()
            },
            ..told
        };
        let as_the_input = self::line(&same);
        assert!(
            as_the_input.contains("-force_key_frames source "),
            "{as_the_input}"
        );
        // In a fragmented MP4 too, which is told that it does not begin
        // at the beginning; and in nothing else.
        let boxed = ProcessSpec {
            container: Some(container::MP4.to_string()),
            ..kept.clone()
        };
        let in_fragments = self::line(&boxed);
        assert!(
            in_fragments.ends_with(
                "-copyts -avoid_negative_ts make_non_negative -f mp4 \
                 -movflags frag_keyframe+delay_moov+default_base_moof+frag_discont pipe:1"
            ),
            "{in_fragments}"
        );
        let wrapped = ProcessSpec {
            container: Some(container::MATROSKA.to_string()),
            ..kept
        };
        assert_eq!(
            arguments(&wrapped, &Settings::default()),
            Err(Refusal::Clock)
        );
    }

    #[test]
    fn a_picture_already_on_the_told_time_keeps_it_and_any_other_is_counted_from_the_inputs_first()
    {
        let kept = |starts_at_ms| ProcessSpec {
            video_codec: Some(video::H264.to_string()),
            keep_clock: Some(true),
            starts_at_ms: Some(starts_at_ms),
            ..spec()
        };
        let line = |spec: &ProcessSpec, picture| {
            arguments_at(spec, &Settings::default(), Some(picture))
                .expect("words")
                .join(" ")
        };
        // The stream says 50000.413 s, and is told so to the millisecond: its times as they are.
        let on_it = line(&kept(50_000_413), 4_500_037_215);
        assert!(
            on_it.contains("-copyts -itsoffset -50000.413500 -f mpegts -i pipe:0"),
            "{on_it}"
        );
        assert!(on_it.contains("-output_ts_offset 50000.413500 "), "{on_it}");
        assert!(on_it.contains("-enc_time_base:v 1/90000"), "{on_it}");
        assert!(
            on_it.contains("expr:gte(t+50000.413,(floor(50000.413/2)+1+n_forced)*2)"),
            "{on_it}"
        );
        // Told another time, or one a millisecond off, the words are those for no time read.
        for told in [600_000, 50_000_412] {
            let spec = kept(told);
            assert_eq!(line(&spec, 4_500_037_215), {
                let words = arguments(&spec, &Settings::default()).expect("words");
                words.join(" ")
            });
            assert!(!line(&spec, 4_500_037_215).contains("-copyts"), "{told}");
        }
        // In the last minute before the stream's clock is at zero again, FFmpeg reads it as before zero.
        let turning = (1_u64 << 33) - 900_000;
        let last = line(&kept(turning / 90), turning);
        assert!(last.contains("-itsoffset 10.000000 "), "{last}");
        assert!(last.contains("-output_ts_offset 95433.717689 "), "{last}");
        // A rate held is resampled from that picture on, and MPEG-2 takes its own rates alone.
        let held = ProcessSpec {
            max_fps_milli: Some(15_000),
            ..kept(1_000)
        };
        assert!(line(&held, 90_000).contains("-copyts"));
        assert!(!line(&held, 90_000).contains("-enc_time_base"));
        let mpeg2 = ProcessSpec {
            video_codec: Some(video::MPEG2.to_string()),
            ..kept(1_000)
        };
        assert!(line(&mpeg2, 90_000).contains("-copyts"));
        assert!(!line(&mpeg2, 90_000).contains("-enc_time_base"));
    }

    #[test]
    fn the_command_keeps_fields_where_they_are_asked_kept() {
        let kept = |codec: &str, interlaced| {
            let asked = ProcessSpec {
                video_codec: Some(codec.to_string()),
                max_height: Some(360),
                keep_fields: true,
                input: StreamInfo {
                    interlaced,
                    ..broadcast()
                },
                ..spec()
            };
            line(&asked)
        };
        for codec in [video::H264, video::MPEG2] {
            let said = kept(codec, Some(true));
            assert!(said.contains(":interl=-1"), "{said}");
            assert!(said.contains("-flags:v +ildct+ilme"), "{said}");
            assert!(!said.contains("bwdif"), "{said}");
            // Marked, every picture would be two fields.
            let progressive = kept(codec, Some(false));
            assert!(!progressive.contains("ildct"), "{progressive}");
        }
    }

    #[test]
    fn told_where_it_begins_any_input_is_stamped_on_the_items_clock_in_any_container() {
        // A Matroska cut from the item at 600 s, its own times begun again.
        let cut = ProcessSpec {
            input: StreamInfo {
                container: Some(container::MATROSKA.to_string()),
                ..broadcast()
            },
            container: Some(container::MPEG_TS.to_string()),
            video_codec: Some(video::H264.to_string()),
            keep_clock: Some(true),
            starts_at_ms: Some(600_000),
            ..ProcessSpec::default()
        };
        let line = line(&cut);
        assert!(!line.contains("-copyts"), "{line}");
        assert!(
            line.ends_with("-output_ts_offset 600.000 -muxdelay 0 -muxpreload 0 -f mpegts pipe:1"),
            "{line}"
        );
        assert!(
            line.contains("-force_key_frames expr:gte(t+600.000,(floor(600.000/2)+1+n_forced)*2)"),
            "{line}"
        );
        // Into fragments, which keep it as it is, and into Matroska, which
        // without a time to begin at is refused.
        let boxed = ProcessSpec {
            container: Some(container::MP4.to_string()),
            ..cut.clone()
        };
        assert!(
            self::line(&boxed)
                .contains("-output_ts_offset 600.000 -avoid_negative_ts disabled -f mp4"),
            "{}",
            self::line(&boxed)
        );
        let wrapped = ProcessSpec {
            container: Some(container::MATROSKA.to_string()),
            ..cut.clone()
        };
        assert!(self::line(&wrapped).contains("-output_ts_offset 600.000 -f matroska"));
        let unsaid = ProcessSpec {
            starts_at_ms: None,
            ..wrapped
        };
        assert_eq!(
            arguments(&unsaid, &Settings::default()),
            Err(Refusal::Clock)
        );
    }

    #[test]
    fn tracks_are_taken_by_number_and_sound_mixed_down_as_asked() {
        let second = ProcessSpec {
            picture_track: 1,
            sound_track: 2,
            audio_codec: Some(audio::AAC.to_string()),
            stereo: true,
            ..spec()
        };
        let line = line(&second);
        assert!(line.contains("-map 0:v:1 -map 0:a:2 "), "{line}");
        assert!(
            line.contains("-af aformat=channel_layouts=stereo|mono -c:a aac"),
            "{line}"
        );
        let held = ProcessSpec {
            max_channels: Some(6),
            max_sample_rate: Some(44_100),
            ..second.clone()
        };
        let held = ProcessSpec {
            stereo: false,
            ..held
        };
        assert_eq!(
            sound_format(&held),
            "aformat=channel_layouts=5.1|stereo|mono:sample_rates=44100|32000|24000|22050|16000"
        );
        // Asked for every sound, a transport stream has them all.
        let every = ProcessSpec {
            every_sound: Some(true),
            ..second
        };
        assert!(self::line(&every).contains("-map 0:v:1 -map 0:a? "));
    }

    #[test]
    fn a_quality_is_each_encoders_own_scale() {
        assert_eq!(constant_quality("libx264", 100), vec!["-crf", "18"]);
        assert_eq!(constant_quality("libx264", 1), vec!["-crf", "51"]);
        assert_eq!(constant_quality("libsvtav1", 50), vec!["-crf", "42"]);
        assert_eq!(constant_quality("mpeg2video", 100), vec!["-q:v", "2"]);
        assert!(constant_quality("aac", 50).is_empty());
    }

    /// What reads a stream that is not a transport stream: probed.
    const PROBED: &str = "-hide_banner -loglevel error -fflags +genpts+discardcorrupt \
        -analyzeduration 2000000 -probesize 2000000 -i pipe:0";

    #[test]
    fn the_sound_alone_of_a_channel_leaves_its_picture_out() {
        let sound = ProcessSpec {
            video: Some(false),
            audio_codec: Some(audio::AAC.to_string()),
            ..spec()
        };
        let input = INPUT.replace(" -map 0:v:0? -map 0:a:0?", " -map 0:a:0");
        assert_eq!(
            line(&sound),
            format!(
                "{input} -af aformat=channel_layouts=7.1|5.1|stereo|mono -c:a aac -b:a 160k \
                 -f mpegts pipe:1"
            )
        );
        assert_eq!(encoders(&sound, &Settings::default()), Ok(vec!["aac"]));
        let out = output_info(&sound);
        assert_eq!(
            (out.has_video, out.video_codec, out.height),
            (Some(false), None, None)
        );
        assert_eq!(out.audio_codec.as_deref(), Some(audio::AAC));

        // As a station streams it, and as a browser takes it.
        let mp3 = ProcessSpec {
            container: Some(container::MP3.to_string()),
            audio_codec: Some(audio::MP3.to_string()),
            ..sound.clone()
        };
        assert!(
            line(&mp3).ends_with("-c:a libmp3lame -b:a 160k -f mp3 pipe:1"),
            "{}",
            line(&mp3)
        );
        let fragments = ProcessSpec {
            container: Some(container::MP4.to_string()),
            ..sound
        };
        assert!(
            line(&fragments).ends_with(
                "-f mp4 -movflags frag_keyframe+empty_moov+default_base_moof -frag_duration 1000000 pipe:1"
            ),
            "{}",
            line(&fragments)
        );
        // Asked for shorter ones, it ends one that often; never longer
        // than it would without a picture to cut by.
        let short = |fragment_ms| ProcessSpec {
            fragment_ms: Some(fragment_ms),
            ..fragments.clone()
        };
        assert!(line(&short(500)).ends_with("-frag_duration 500000 pipe:1"));
        assert!(line(&short(4000)).ends_with("-frag_duration 1000000 pipe:1"));
    }

    #[test]
    fn a_picture_is_fragmented_by_time_as_well_only_when_asked() {
        let boxed = |fragment_ms| ProcessSpec {
            input: broadcast(),
            container: Some(container::MP4.to_string()),
            video_codec: Some(video::H264.to_string()),
            audio_codec: Some(audio::AAC.to_string()),
            fragment_ms,
            ..ProcessSpec::default()
        };
        assert!(!line(&boxed(None)).contains("-frag_duration"));
        assert!(!line(&boxed(Some(0))).contains("-frag_duration"));
        let asked = line(&boxed(Some(500)));
        assert!(
            asked.ends_with(
                "-movflags frag_keyframe+empty_moov+default_base_moof -frag_duration 500000 pipe:1"
            ),
            "{asked}"
        );
    }

    #[test]
    fn a_station_is_given_a_blank_picture_when_one_is_insisted_on() {
        let television = ProcessSpec {
            video: Some(true),
            container: Some(container::MPEG_TS.to_string()),
            video_codec: Some(video::H264.to_string()),
            audio_codec: Some(audio::AAC.to_string()),
            ..station()
        };
        assert_eq!(
            line(&television),
            format!(
                "{PROBED} -f lavfi -i color=c=black:s=1280x720:r=5 -map 1:v:0 -map 0:a:0? -shortest \
                 -c:v libx264 -preset veryfast -tune zerolatency -pix_fmt yuv420p \
                 -force_key_frames expr:gte(t,n_forced*2) \
                 -af aformat=channel_layouts=7.1|5.1|stereo|mono -c:a aac -b:a 160k -f mpegts pipe:1"
            )
        );
        let out = output_info(&television);
        assert_eq!(
            (out.has_video, out.video_codec.as_deref(), out.height),
            (Some(true), Some(video::H264), Some(720))
        );
        // On the processor, whatever device there is.
        let device = Settings {
            hardware: Hardware::of("vaapi:/dev/dri/renderD128"),
            ..Settings::default()
        };
        assert_eq!(encoders(&television, &device), Ok(vec!["libx264", "aac"]));
    }

    #[test]
    fn a_station_asked_for_other_sound_has_only_its_sound_converted() {
        let aac = ProcessSpec {
            audio_codec: Some(audio::AAC.to_string()),
            container: Some(container::ADTS.to_string()),
            ..station()
        };
        assert_eq!(
            line(&aac),
            format!(
                "{PROBED} -map 0:a:0 -af aformat=channel_layouts=7.1|5.1|stereo|mono \
                 -c:a aac -b:a 160k -f adts pipe:1"
            )
        );
        assert_eq!(output_info(&aac).has_video, Some(false));

        // With no container asked for, the one the new sound is streamed
        // in: an MP3 file cannot hold AAC, nor a picture.
        let unnamed = ProcessSpec {
            container: None,
            ..aac
        };
        assert!(
            line(&unnamed).ends_with("-f adts pipe:1"),
            "{}",
            line(&unnamed)
        );
        assert_eq!(
            output_info(&unnamed).container.as_deref(),
            Some(container::ADTS)
        );
        let ac3 = ProcessSpec {
            audio_codec: Some(audio::AC3.to_string()),
            ..station()
        };
        assert!(line(&ac3).ends_with("-f mpegts pipe:1"), "{}", line(&ac3));
        let pictured = ProcessSpec {
            video: Some(true),
            ..station()
        };
        assert!(
            line(&pictured).ends_with("-c:a copy -f mpegts pipe:1"),
            "{}",
            line(&pictured)
        );
    }
}
