//! A conversion made on FFmpeg's own libraries.
//!
//! A [`Conversion`] is one the libraries make here, with no `ffmpeg`
//! program: a picture decoded, filtered and encoded, or handed on, or
//! made where a station has none; the sound encoded or handed on; and
//! both written as a transport stream, a fragmented MP4, Matroska, or
//! the sound alone as it is streamed. What it reads and what it writes
//! are named as the libraries name them, which for a stream is a pipe:
//! `pipe:0` and `pipe:1` in a program that converts its standard input,
//! or the numbers of two pipes of this process.
//!
//! Being the one that hands each picture to the encoder is what a
//! command line has no word for: a picture is made a keyframe by being
//! marked as one, and the time it has on the input's clock is the time
//! it is written with.
//!
//! Where it runs is for whoever calls it. On a thread of the host, a
//! decoder that crashes on a damaged stream takes the host with it;
//! in a program of its own it ends that program.

use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Mutex, MutexGuard, Once, PoisonError};

use ffmpeg_next as ffmpeg;

use crate::media::{Codec, ProcessSpec, TranscoderCapabilities, audio, container, video};

use ffmpeg::format::stream::Disposition;
use ffmpeg::util::error::EAGAIN;
use ffmpeg::{
    ChannelLayout, Dictionary, Error, Packet, Rational, Rescale, codec, decoder, encoder, filter,
    format, frame, media, picture, threading,
};

use crate::arguments::{
    BLANK, DEINTERLACE, Keyframes, Settings, VIDEO_FLOOR_KBPS, audio_encoder, blank,
    chosen_video_encoder, encoded_video_codec, fitted_to_multiples, keyframes_of, output_container,
    output_video_codec, pictureless, scaled, system_decoders, system_encoders, video_encoder,
};
use crate::raw;

/// How far apart keyframes are put, in nanoseconds: the two seconds
/// every conversion of a stream agrees on.
const GRID_NS: i64 = 2_000_000_000;
/// How far the first picture's own time may be from when a conversion
/// was told it begins and still be on the same clock, in nanoseconds:
/// the first picture encoded has been seen to come as much as a second
/// after the one the input began with.
const NEAR_NS: i64 = 5_000_000_000;

/// A picture this close before one of the clock's two seconds is taken
/// for the first of it: pictures are not exactly on a clock.
const EARLY_NS: i64 = 5_000_000;

/// How far the input's clock may go back, or forward, between one frame
/// and the next of the same stream before it is taken to have jumped, in
/// seconds. Less than that back is frames out of order, and less than
/// that forward is frames lost.
const JUMP_BACK_SECONDS: i64 = 1;
const JUMP_AHEAD_SECONDS: i64 = 10;

/// How many frames may wait for the output to be begun, which it is when
/// what every stream of it is has been seen. A stream that has not shown
/// itself by then is left out.
const WAITING: usize = 1200;

/// How many pictures one step of a conversion may have ready for the
/// next before it waits for it.
const HANDED_ON: usize = 4;

/// How many times in a row the input may fail to give a frame before it
/// is given up on.
const FAILED_READS: u32 = 64;

/// The worker's program, by the name it is installed with.
pub const WORKER: &str = "cibucan-ffmpeg-worker";

/// The same program as an Android package carries it: all a package
/// may run is in its library directory, under a library's name.
pub const PACKED_WORKER: &str = "libcibucan_ffmpeg_worker.so";

/// The picture's place among the streams of the output. The sounds have
/// the places after it.
const PICTURE: usize = 0;

/// A stream's clock counted in nanoseconds.
const NANOSECONDS: Rational = Rational(1, 1_000_000_000);

/// The clock a stream of MPEG times is counted in, which is the one
/// times are kept in where the input has no picture to give its own.
const MPEG_CLOCK: Rational = Rational(1, 90_000);

/// The containers written here, by the names the contract and FFmpeg
/// both have for them.
const CONTAINERS: [&str; 5] = [
    container::MPEG_TS,
    container::MP4,
    container::MATROSKA,
    container::ADTS,
    container::MP3,
];

/// The codecs a build is asked whether it encodes and decodes, as the
/// contract names them.
const VIDEO_CODECS: [&str; 4] = [video::H264, video::HEVC, video::AV1, video::MPEG2];
const AUDIO_CODECS: [&str; 6] = [
    audio::AAC,
    audio::AC3,
    audio::EAC3,
    audio::MP2,
    audio::MP3,
    audio::OPUS,
];

fn started() -> Result<(), String> {
    static STARTED: Once = Once::new();
    let mut failed = None;
    STARTED.call_once(|| failed = ffmpeg::init().err());
    match failed {
        None => Ok(()),
        Some(why) => Err(format!("FFmpeg's libraries could not be started: {why}")),
    }
}

/// The processor's encoder of a picture codec this build has: the one the command uses when there, else an
/// LGPL one. A build of the libraries need not have the GPL ones.
pub(crate) fn own_encoder(codec: &str) -> Option<&'static str> {
    let all = crate::arguments::video_encoders(codec);
    all.iter()
        .copied()
        .find(|name| encodes(name))
        .or(all.first().copied())
}

/// Whether the libraries this process loaded have an encoder, by
/// FFmpeg's name for it.
pub fn encodes(encoder: &str) -> bool {
    started().is_ok() && encoder::find_by_name(encoder).is_some()
}

/// What the libraries this process loaded can do, as far as this
/// provider uses them: there is no asking them for everything they
/// have, so each encoder and decoder is asked for by name.
pub fn capabilities() -> Result<TranscoderCapabilities, String> {
    started()?;
    let listed = |media: &str, codec: &str, found: Option<ffmpeg::Codec>| {
        found.map(|found| Codec {
            name: found.name().to_string(),
            media: media.to_string(),
            codec: Some(codec.to_string()),
            hwaccel: None,
        })
    };
    let video = VIDEO_CODECS.iter().map(|codec| ("video", *codec));
    let audio = AUDIO_CODECS.iter().map(|codec| ("audio", *codec));
    let codecs: Vec<(&str, &str)> = video.chain(audio).collect();
    let encoders = codecs.iter().filter_map(|(media, codec)| {
        let name = own_encoder(codec).or_else(|| audio_encoder(codec))?;
        listed(media, codec, encoder::find_by_name(name))
    });
    let decoders = codecs
        .iter()
        .filter_map(|(media, codec)| listed(media, codec, decoder::find_by_name(codec)));
    let version = ffmpeg::format::version();
    Ok(TranscoderCapabilities {
        engine: format!(
            "FFmpeg's libraries (libavformat {}.{}.{})",
            version >> 16,
            (version >> 8) & 0xff,
            version & 0xff
        ),
        // A graphics device is the command's.
        hwaccels: Vec::new(),
        encoders: encoders.collect(),
        decoders: decoders.collect(),
        notices: Some(vec![crate::discover::notice(
            Some(format!(
                "libavformat {}.{}.{}",
                version >> 16,
                (version >> 8) & 0xff,
                version & 0xff
            )),
            // What the libraries linked say of themselves.
            ffmpeg::util::license().to_string(),
        )]),
    })
}

/// What a conversion says of itself on standard error, where that is
/// read: which codec it found to use. Nothing in a host, whose
/// standard error is its log.
fn told(what: &str) {
    if SAYS.load(core::sync::atomic::Ordering::Relaxed) {
        eprintln!("{what}");
    }
}

/// Runs `tried` with the libraries saying nothing: a codec of the
/// system's that is not there says so loudly, and that it is not there
/// is no error of the conversion's.
fn quietly<T>(tried: impl FnOnce() -> T) -> T {
    let was = ffmpeg::log::get_level();
    ffmpeg::log::set_level(ffmpeg::log::Level::Quiet);
    let found = tried();
    if let Ok(was) = was {
        ffmpeg::log::set_level(was);
    }
    found
}

/// Whether a conversion says what it found: a program run for one does.
static SAYS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// How much the libraries say on standard error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Said {
    /// What went wrong with a stream: for a program whose last words
    /// are its error message.
    Errors,
    /// Nothing short of what ends the process: for a host, whose
    /// standard error is its log.
    Nothing,
}

/// Sets how much the libraries say, for the whole process.
pub fn say(said: Said) {
    SAYS.store(said == Said::Errors, core::sync::atomic::Ordering::Relaxed);
    if started().is_ok() {
        ffmpeg::log::set_level(match said {
            Said::Errors => ffmpeg::log::Level::Error,
            Said::Nothing => ffmpeg::log::Level::Fatal,
        });
    }
}

/// How a picture is encoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Encoding {
    /// The codec, as the contract names it.
    pub codec: String,
    /// Whether the picture is deinterlaced first.
    pub deinterlace: bool,
    /// The widest the picture may be, in pixels.
    pub max_width: Option<u32>,
    /// The tallest the picture may be, in pixels.
    pub max_height: Option<u32>,
    /// The most pictures a second, in thousandths.
    pub max_fps_milli: Option<u32>,
    /// The bitrate the picture is held to, in kilobits per second.
    pub kbps: Option<u32>,
    /// The speed-for-size preset of the encoders that have one.
    pub preset: String,
    /// Which pictures are keyframes.
    pub keyframes: Keyframes,
    /// Whether the system's own encoder and decoder are tried before
    /// FFmpeg's.
    pub system: bool,
}

/// What is done about the picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Picture {
    /// There is none in what is written.
    None,
    /// The input's, handed on as it is.
    AsItIs,
    /// The input's, decoded and encoded.
    Encoded(Encoding),
    /// One that is made, black, for an input that has none.
    Blank(Encoding),
}

/// What is done about the sound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sound {
    /// Handed on as it is.
    AsItIs,
    /// Decoded and encoded again.
    Encoded {
        /// The codec, as the contract names it.
        codec: String,
        /// The bitrate, in kilobits per second.
        kbps: u32,
        /// At most this many channels: more are mixed down, to two or one.
        channels: Option<u16>,
    },
}

/// One conversion the libraries make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conversion {
    /// The container written, as the contract names it.
    pub container: String,
    /// What is done about the picture.
    pub picture: Picture,
    /// What is done about the sound.
    pub sound: Sound,
    /// Whether every sound track of the input is written, and not the
    /// first alone.
    pub every_sound: bool,
    /// Whether the output has the input's times. Otherwise it counts
    /// from its first frame.
    pub keep_clock: bool,
    /// The longest a fragment of an MP4 is, in milliseconds, when one
    /// is to end more often than at each keyframe.
    pub fragment_ms: Option<u32>,
    /// Which tracks are taken, and where on the item's clock the input
    /// begins.
    pub tracks: Tracks,
}

/// Which of the input's tracks a conversion takes, and where on the
/// item's clock the input begins when the output is stamped on it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tracks {
    /// The picture, counted from 0 among the input's pictures.
    pub picture: u32,
    /// The sound, counted from 0 among the input's sounds, unless every
    /// one is written.
    pub sound: u32,
    /// The time the input's first frame is given, in milliseconds,
    /// whatever its own is.
    pub began_ms: Option<u64>,
}

impl Conversion {
    /// The conversion that performs `spec`, when it is one the libraries
    /// make here. What they do not is the command's: anything on a
    /// graphics device.
    pub fn of(spec: &ProcessSpec, settings: &Settings) -> Option<Conversion> {
        let to = output_container(spec);
        if !CONTAINERS.contains(&to.as_str()) {
            return None;
        }
        // Sound mixed down is mixed here when it is encoded; resampled, or a constant quality, is the command's.
        let mixed = spec.stereo || spec.max_channels.is_some();
        let shaped = (mixed && spec.audio_codec.is_none()) || spec.max_sample_rate.is_some();
        if shaped || spec.quality.is_some() {
            return None;
        }
        let channels = match spec.max_channels {
            Some(most) => Some(u16::try_from(most.clamp(1, 2)).unwrap_or(2)),
            None => spec.stereo.then_some(2),
        };
        let keep_clock = spec.keep_clock == Some(true);
        let encoding = |codec: String, keyframes: Keyframes| {
            // On the processor, with an encoder there is a name for.
            let on_processor = chosen_video_encoder(spec, &codec, settings)?.1;
            (!on_processor).then(|| Encoding {
                codec,
                deinterlace: spec.deinterlace,
                max_width: spec.max_width,
                max_height: spec.max_height,
                max_fps_milli: spec.max_fps_milli,
                kbps: spec.max_bitrate_kbps.map(|total| {
                    total
                        .saturating_sub(settings.audio_kbps)
                        .max(VIDEO_FLOOR_KBPS)
                }),
                preset: settings.preset.clone(),
                keyframes,
                system: settings.system,
            })
        };
        let picture = if blank(spec) {
            // A picture that is made has no keyframes of an input's.
            let keyframes = match keyframes_of(spec) {
                Keyframes::Source => Keyframes::Counted,
                Keyframes::Found { began_ms } => Keyframes::Clock { began_ms },
                by => by,
            };
            Picture::Blank(encoding(output_video_codec(spec), keyframes)?)
        } else if pictureless(spec) {
            Picture::None
        } else {
            match encoded_video_codec(spec) {
                Some(codec) => Picture::Encoded(encoding(codec, keyframes_of(spec))?),
                None => Picture::AsItIs,
            }
        };
        let sound = match &spec.audio_codec {
            Some(codec) => Sound::Encoded {
                codec: audio_encoder(codec).map(|_| codec.clone())?,
                kbps: settings.audio_kbps,
                channels,
            },
            None => Sound::AsItIs,
        };
        let stream = to == container::MPEG_TS;
        // The two that are one kind of sound and nothing else.
        let alone = match to.as_str() {
            container::ADTS => Some(audio::AAC),
            container::MP3 => Some(audio::MP3),
            _ => None,
        };
        let fits_alone = alone.is_none_or(|holds| {
            let that = matches!(&sound, Sound::Encoded { codec, .. } if codec == holds);
            picture == Picture::None && that
        });
        let began_ms = spec.starts_at_ms.filter(|_| keep_clock);
        let clocked = !keep_clock || stream || to == container::MP4 || began_ms.is_some();
        let made = fits_alone && clocked;
        let every_sound = spec.every_sound.unwrap_or(settings.every_sound)
            && stream
            && matches!(picture, Picture::Encoded(_) | Picture::AsItIs);
        made.then_some(Conversion {
            container: to,
            picture,
            sound,
            every_sound,
            keep_clock,
            fragment_ms: spec.fragment_ms.filter(|ms| *ms > 0),
            tracks: Tracks {
                picture: spec.picture_track,
                sound: spec.sound_track,
                began_ms,
            },
        })
    }

    /// The encoders the conversion needs, by FFmpeg's names.
    pub fn encoders(&self) -> Vec<&'static str> {
        let picture = match &self.picture {
            Picture::Encoded(encoding) | Picture::Blank(encoding) => own_encoder(&encoding.codec),
            _ => None,
        };
        let sound = match &self.sound {
            Sound::Encoded { codec, .. } => audio_encoder(codec),
            Sound::AsItIs => None,
        };
        picture.into_iter().chain(sound).collect()
    }

    /// Whether the libraries this process loaded have what the
    /// conversion encodes with: for its picture FFmpeg's own encoder or,
    /// where the system's are tried, one of those.
    pub fn can_be_made(&self) -> bool {
        let picture = match &self.picture {
            Picture::Encoded(encoding) | Picture::Blank(encoding) => {
                let own = own_encoder(&encoding.codec).into_iter();
                let systems = system_encoders(&encoding.codec).iter().copied();
                own.chain(systems.filter(|_| encoding.system)).any(encodes)
            }
            _ => true,
        };
        let sound = match &self.sound {
            Sound::Encoded { codec, .. } => audio_encoder(codec).is_some_and(encodes),
            Sound::AsItIs => true,
        };
        picture && sound
    }

    /// The conversion as words, for a program that is started to make
    /// it: [`Conversion::from_words`] reads them back.
    pub fn words(&self) -> Vec<String> {
        let mut words = vec![format!("to={}", self.container)];
        let mut say = |name: &str, value: Option<String>| {
            words.extend(value.map(|value| format!("{name}={value}")));
        };
        let encoding = match &self.picture {
            Picture::None => {
                say("picture", Some("none".to_string()));
                None
            }
            Picture::AsItIs => {
                say("picture", Some("copy".to_string()));
                None
            }
            Picture::Encoded(encoding) => {
                say("picture", Some(encoding.codec.clone()));
                Some(encoding)
            }
            Picture::Blank(encoding) => {
                say("picture", Some(format!("blank:{}", encoding.codec)));
                Some(encoding)
            }
        };
        if let Some(encoding) = encoding {
            let number = |value: Option<u32>| value.map(|value| value.to_string());
            say("preset", Some(encoding.preset.clone()));
            say("width", number(encoding.max_width));
            say("height", number(encoding.max_height));
            say("fps", number(encoding.max_fps_milli));
            say("video", number(encoding.kbps));
            say(
                "keyframes",
                match encoding.keyframes {
                    Keyframes::Counted => None,
                    Keyframes::Clock { began_ms } => Some(began_ms.to_string()),
                    Keyframes::Source => Some("source".to_string()),
                    Keyframes::Found { began_ms } => Some(format!("found:{began_ms}")),
                },
            );
            say(
                "deinterlace",
                encoding.deinterlace.then(|| "yes".to_string()),
            );
            say("codecs", encoding.system.then(|| "system".to_string()));
        }
        say(
            "sound",
            Some(match &self.sound {
                Sound::AsItIs => "copy".to_string(),
                Sound::Encoded {
                    codec,
                    kbps,
                    channels: None,
                } => format!("{codec}:{kbps}"),
                Sound::Encoded {
                    codec,
                    kbps,
                    channels: Some(most),
                } => format!("{codec}:{kbps}:{most}"),
            }),
        );
        say("sounds", self.every_sound.then(|| "all".to_string()));
        say("clock", self.keep_clock.then(|| "kept".to_string()));
        say("fragment", self.fragment_ms.map(|ms| ms.to_string()));
        let track = |number: u32| (number > 0).then(|| number.to_string());
        say("picture_track", track(self.tracks.picture));
        say("sound_track", track(self.tracks.sound));
        say("began", self.tracks.began_ms.map(|ms| ms.to_string()));
        words
    }

    /// The conversion [`Conversion::words`] wrote.
    pub fn from_words<W>(words: W) -> Result<Conversion, String>
    where
        W: IntoIterator<Item = String>,
    {
        let mut conversion = Conversion {
            container: container::MPEG_TS.to_string(),
            picture: Picture::None,
            sound: Sound::AsItIs,
            every_sound: false,
            keep_clock: false,
            fragment_ms: None,
            tracks: Tracks::default(),
        };
        let mut encoding = Encoding {
            codec: String::new(),
            deinterlace: false,
            max_width: None,
            max_height: None,
            max_fps_milli: None,
            kbps: None,
            preset: Settings::default().preset,
            keyframes: Keyframes::Counted,
            system: false,
        };
        // What the picture is to be: nothing, a copy, or encoded, made
        // or not.
        let mut shown = (false, false);
        for word in words {
            let Some((name, value)) = word.split_once('=') else {
                return Err(format!("`{word}` is not something a conversion has"));
            };
            let number = || {
                value
                    .parse::<u32>()
                    .map(Some)
                    .map_err(|_| format!("`{word}` does not give a number"))
            };
            match name {
                "to" if CONTAINERS.contains(&value) => conversion.container = value.to_string(),
                "to" => return Err(format!("`{word}` is not a container written here")),
                "picture" => match value {
                    "none" => conversion.picture = Picture::None,
                    "copy" => conversion.picture = Picture::AsItIs,
                    made => {
                        let codec = made.strip_prefix("blank:");
                        shown = (true, codec.is_some());
                        encoding.codec = codec.unwrap_or(made).to_string();
                        if video_encoder(&encoding.codec).is_none() {
                            return Err(format!("`{word}` names no picture encoded here"));
                        }
                    }
                },
                "preset" => encoding.preset = value.to_string(),
                "width" => encoding.max_width = number()?,
                "height" => encoding.max_height = number()?,
                "fps" => encoding.max_fps_milli = number()?,
                "video" => encoding.kbps = number()?,
                "keyframes" if value == "source" => encoding.keyframes = Keyframes::Source,
                "keyframes" => {
                    let (found, began) = match value.strip_prefix("found:") {
                        Some(began) => (true, began),
                        None => (false, value),
                    };
                    let began_ms = began
                        .parse()
                        .map_err(|_| format!("`{word}` does not give a time"))?;
                    encoding.keyframes = match found {
                        true => Keyframes::Found { began_ms },
                        false => Keyframes::Clock { began_ms },
                    };
                }
                "deinterlace" => encoding.deinterlace = true,
                "codecs" if value == "system" => encoding.system = true,
                "codecs" => return Err(format!("`{word}` names no codecs there are")),
                "sound" if value == "copy" => conversion.sound = Sound::AsItIs,
                "sound" => {
                    let (value, channels) = match value.splitn(3, ':').nth(2) {
                        Some(most) => (
                            value.rsplit_once(':').map_or(value, |(rest, _)| rest),
                            Some(
                                most.parse::<u16>()
                                    .map_err(|_| format!("`{word}` names no channels"))?,
                            ),
                        ),
                        None => (value, None),
                    };
                    let encoded = value.split_once(':').and_then(|(codec, kbps)| {
                        audio_encoder(codec)?;
                        Some((codec.to_string(), kbps.parse().ok()?))
                    });
                    let (codec, kbps) =
                        encoded.ok_or_else(|| format!("`{word}` names no sound encoded here"))?;
                    conversion.sound = Sound::Encoded {
                        codec,
                        kbps,
                        channels,
                    };
                }
                "sounds" => conversion.every_sound = true,
                "clock" => conversion.keep_clock = true,
                "fragment" => conversion.fragment_ms = number()?,
                "picture_track" => conversion.tracks.picture = number()?.unwrap_or(0),
                "sound_track" => conversion.tracks.sound = number()?.unwrap_or(0),
                "began" => {
                    let began = value
                        .parse()
                        .map_err(|_| format!("`{word}` does not give a time"))?;
                    conversion.tracks.began_ms = Some(began);
                }
                _ => return Err(format!("`{word}` is not something a conversion has")),
            }
        }
        match shown {
            (true, false) => conversion.picture = Picture::Encoded(encoding),
            (true, true) => conversion.picture = Picture::Blank(encoding),
            (false, _) => {}
        }
        Ok(conversion)
    }

    /// What the muxer is told beyond what it is: a fragmented MP4, since
    /// a plain one needs to seek back to its start, cut at keyframes or
    /// with no picture by time, and when the clock is kept told that it
    /// does not begin at the beginning and is not to move times it
    /// takes for negative.
    fn muxer_options(&self) -> Vec<(&'static str, String)> {
        let mut options = Vec::new();
        if self.container == container::MP4 {
            let begun = if self.keep_clock { "+frag_discont" } else { "" };
            // What says what the streams are is written first: at once
            // when encoders said it, and after the first fragment's
            // frames when a stream is handed on, since some (AC-3) are
            // only described by their first frame.
            let handed_on = self.picture == Picture::AsItIs || self.sound == Sound::AsItIs;
            let described = if handed_on {
                "delay_moov"
            } else {
                "empty_moov"
            };
            options.push((
                "movflags",
                format!("frag_keyframe+{described}+default_base_moof{begun}"),
            ));
            if self.keep_clock {
                options.push(("avoid_negative_ts", "disabled".to_string()));
            }
            // Fragments are cut at keyframes of a picture: with none, by
            // time, and by time as well when shorter ones are asked for.
            let by_time = match (self.fragment_ms, self.picture == Picture::None) {
                (Some(ms), true) => Some(u64::from(ms.min(1000)) * 1000),
                (Some(ms), false) => Some(u64::from(ms) * 1000),
                (None, true) => Some(1_000_000),
                (None, false) => None,
            };
            if let Some(microseconds) = by_time {
                options.push(("frag_duration", microseconds.to_string()));
            }
        }
        options
    }

    /// Converts `input` into `output`, both named as FFmpeg names what
    /// it opens, until the input is over. Returns then, or with why it
    /// could not go on.
    pub fn run(
        &self,
        input: impl std::io::Read + Send + 'static,
        output: impl std::io::Write + Send + 'static,
    ) -> Result<(), String> {
        started()?;
        let mut options = Dictionary::new();
        // Broadcast streams arrive with errors and without a clean
        // start: drop what is corrupt and make up the timestamps that
        // are missing. Two seconds of looking at the input, not the
        // default five: this is the wait before the first output byte.
        // A picture handed on into a container that describes it first
        // is looked at until it has shown what it is, which it does at
        // a keyframe; looking stops as soon as it has.
        let described_first_as_it_is =
            self.picture == Picture::AsItIs && self.container != container::MPEG_TS;
        let look = if described_first_as_it_is {
            "6000000"
        } else {
            "2000000"
        };
        options.set("fflags", "+genpts+discardcorrupt");
        options.set("analyzeduration", look);
        options.set("probesize", look);
        let mut read = raw::input_from(Box::new(input), options)
            .map_err(|why| format!("the input could not be read: {why}"))?;
        let written = raw::output_to(Box::new(output), &self.container)
            .map_err(|why| format!("the output could not be opened: {why}"))?;
        // Where a container says once, up front, what its streams are,
        // the encoders say it there and not in every frame.
        let described_first = written
            .format()
            .flags()
            .contains(format::Flags::GLOBAL_HEADER);

        let of_kind = |kind: media::Type| {
            let streams = read.streams();
            let found: Vec<_> = streams
                .filter(|stream| stream.parameters().medium() == kind)
                .filter(|stream| !stream.disposition().contains(Disposition::ATTACHED_PIC))
                .map(|stream| stream.index())
                .collect();
            found
        };
        let pictures = of_kind(media::Type::Video);
        let mut heard = of_kind(media::Type::Audio);
        if !self.every_sound {
            let asked = self.tracks.sound as usize;
            if self.tracks.sound > 0 && heard.len() <= asked {
                return Err(format!("the input has no sound track {asked}"));
            }
            heard = heard.into_iter().skip(asked).take(1).collect();
        }
        let asked = self.tracks.picture as usize;
        if self.tracks.picture > 0 && pictures.len() <= asked && self.picture != Picture::None {
            return Err(format!("the input has no picture track {asked}"));
        }

        // What is done with the input's picture, if anything is.
        let mut steps = None;
        let mut handed_on = None;
        let mut made = None;
        let mut base = MPEG_CLOCK;
        match (&self.picture, pictures.get(asked)) {
            (Picture::Encoded(encoding), Some(index)) => {
                let stream = read.stream(*index).ok_or("the picture is gone")?;
                base = stream.time_base();
                steps = Some(Steps::of(
                    encoding,
                    self.keep_clock,
                    described_first,
                    &stream,
                )?);
            }
            (Picture::AsItIs, Some(index)) => {
                let stream = read.stream(*index).ok_or("the picture is gone")?;
                base = stream.time_base();
                let copied = HandedOn::of(&stream, PICTURE);
                let needs = matches!(stream.parameters().id(), codec::Id::H264 | codec::Id::HEVC);
                if described_first && needs && !raw::described(&copied.described) {
                    return Err("the picture did not show what it is in six seconds".to_string());
                }
                handed_on = Some(copied);
            }
            (Picture::Blank(encoding), _) => {
                made = Some(Made::new(encoding, self.keep_clock, described_first)?);
            }
            _ => {}
        }
        let mut sounds = Vec::new();
        for (place, index) in heard.iter().enumerate() {
            let stream = read.stream(*index).ok_or("the sound is gone")?;
            sounds.push(Heard::of(
                &self.sound,
                described_first,
                &stream,
                PICTURE + 1 + place,
            )?);
        }
        let shown = steps.is_some() || handed_on.is_some() || made.is_some();
        if !shown && sounds.is_empty() {
            return Err("the input has nothing this conversion takes".to_string());
        }

        let mut output = Written::new(written, self.muxer_options(), 1 + sounds.len());
        // What a transport stream called a codec is not what these call it.
        output.own_names = self.container != container::MPEG_TS;
        output.slots[PICTURE].wanted = shown;
        output.slots[PICTURE].handed_on = handed_on.is_some();
        if let Some(HandedOn { described, .. }) = &handed_on {
            output.describe(PICTURE, described.clone())?;
        }
        for sound in &sounds {
            output.slots[sound.slot].language = sound.language.clone();
            output.slots[sound.slot].handed_on = !matches!(sound.how, How::Encoded(_));
            if let How::AsItIs(described) = &sound.how {
                output.describe(sound.slot, described.clone())?;
            }
        }
        let written = Mutex::new(output);
        let mut timeline = match self.tracks.began_ms {
            Some(began_ms) if self.keep_clock => Timeline::begun(began_ms, base, 1 + sounds.len()),
            _ => Timeline::new(self.keep_clock, base, 1 + sounds.len()),
        };

        let (to_filter, from_decoder) = sync_channel(HANDED_ON);
        let (to_encoder, from_filter) = sync_channel::<Ready>(HANDED_ON);
        let (mut decoded, filtered, encoded) = match steps {
            Some(steps) => (
                Some(steps.decoded),
                Some(steps.filtered),
                Some(steps.encoded),
            ),
            None => (
                None,
                None,
                made.as_mut().and_then(|made| made.encoded.take()),
            ),
        };
        let went = std::thread::scope(|threads| {
            let thread = |name: &str| std::thread::Builder::new().name(name.to_string());
            // What a made picture is handed to: the encoder, directly.
            let to_made = to_encoder.clone();
            let filtering = match filtered {
                Some(filtered) => Some(
                    thread("filtering")
                        .spawn_scoped(threads, move || filtered.run(from_decoder, to_encoder))
                        .map_err(said_of_a_thread)?,
                ),
                None => {
                    drop(to_encoder);
                    None
                }
            };
            let encoding = match encoded {
                Some(encoded) => Some(
                    thread("encoding")
                        .spawn_scoped(threads, || encoded.run(from_filter, &written))
                        .map_err(said_of_a_thread)?,
                ),
                None => None,
            };

            // This thread reads the input, decodes it, and does all
            // there is to do to the sound, which is little.
            let read = (|| {
                let mut failed = 0;
                loop {
                    let mut packet = Packet::empty();
                    match packet.read(&mut read) {
                        Ok(()) => failed = 0,
                        Err(Error::Eof) => break,
                        Err(Error::Other { errno: EAGAIN }) => continue,
                        Err(why) => {
                            failed += 1;
                            if failed > FAILED_READS {
                                return Err(format!("the input could not be read: {why}"));
                            }
                            continue;
                        }
                    }
                    let of = packet.stream();
                    if let Some(decoded) = decoded.as_mut().filter(|decoded| decoded.index == of) {
                        decoded.take(Some(&packet), &mut timeline, &to_filter)?;
                    } else if let Some(copied) =
                        handed_on.as_ref().filter(|copied| copied.index == of)
                    {
                        copied.take(packet, &mut timeline, &written)?;
                    } else if let Some(sound) = sounds.iter_mut().find(|sound| sound.index == of) {
                        sound.take(Some(packet), &mut timeline, &written)?;
                        if let (Some(made), Some(at)) = (made.as_mut(), timeline.last[sound.slot]) {
                            made.up_to(at, timeline.base, &to_made)?;
                        }
                    }
                }
                if let Some(decoded) = &mut decoded {
                    decoded.take(None, &mut timeline, &to_filter)?;
                }
                for sound in &mut sounds {
                    sound.take(None, &mut timeline, &written)?;
                }
                Ok(())
            })();
            // Nothing more comes, which is what ends the steps after.
            drop(to_filter);
            drop(to_made);
            let joined = |step: Option<std::thread::ScopedJoinHandle<'_, Result<(), String>>>| {
                step.map_or(Ok(()), |step| {
                    step.join()
                        .unwrap_or_else(|_| Err("a step of the conversion gave up".to_string()))
                })
            };
            // The step furthest on that failed is the one that knows
            // why: the ones before it only found it gone.
            let filtered = joined(filtering);
            joined(encoding).and(filtered).and(read)
        });
        went?;
        written
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .end()
    }
}

/// What a thread that could not be started is said as.
fn said_of_a_thread(why: std::io::Error) -> String {
    format!("a thread could not be started: {why}")
}

/// What the worker program does: the conversion `words` describe, from
/// standard input to standard output. Why it could not is said on
/// standard error, as the last thing there.
pub fn work<W>(words: W) -> std::process::ExitCode
where
    W: IntoIterator<Item = String>,
{
    say(Said::Errors);
    let went = Conversion::from_words(words)
        .and_then(|conversion| conversion.run(std::io::stdin(), std::io::stdout()));
    match went {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// What a library call that failed is said as.
fn said<'a>(what: &'a str) -> impl Fn(Error) -> String + 'a {
    move |why| format!("{what}: {why}")
}

/// Where the output's clock is against the input's.
///
/// An output that keeps the input's clock has its times as they are.
/// One that does not counts from its first frame, and goes on counting
/// across a jump of the input's clock as if there had been none.
struct Timeline {
    kept: bool,
    /// The time base the difference is kept in: the picture's.
    base: Rational,
    /// What is added to a time of the input, once there has been one.
    shift: Option<i64>,
    /// Where the first frame is put, in ticks of `base`: zero, or where
    /// on the item's clock the input began.
    starts: i64,
    /// The last time each stream of the output was given.
    last: Vec<Option<i64>>,
}

impl Timeline {
    fn new(kept: bool, base: Rational, streams: usize) -> Timeline {
        Timeline {
            kept,
            base,
            shift: None,
            starts: 0,
            last: vec![None; streams],
        }
    }

    /// One that puts the input's first frame at `began_ms` on the item's
    /// clock, whatever the input's own times are, and counts on from it.
    fn begun(began_ms: u64, base: Rational, streams: usize) -> Timeline {
        let began = i64::try_from(began_ms).unwrap_or(i64::MAX);
        Timeline {
            starts: began.rescale(Rational(1, 1000), base),
            ..Timeline::new(false, base, streams)
        }
    }

    /// Where on the output's clock something of `stream` is that is at
    /// `at` on the input's, both in ticks of `base`.
    fn place(&mut self, stream: usize, at: i64, base: Rational) -> Result<i64, String> {
        let ticks = |seconds: i64| seconds.rescale(Rational(1, 1), self.base);
        let at = at.rescale(base, self.base);
        let last = self.last[stream];
        let jumped = last.is_some_and(|last| {
            let from = at + self.shift.unwrap_or(0);
            from < last - ticks(JUMP_BACK_SECONDS) || from > last + ticks(JUMP_AHEAD_SECONDS)
        });
        let placed = match (self.kept, jumped, last) {
            // A clock that is kept is the input's, and going forward is
            // what a clock does.
            (true, true, Some(last)) if at < last => {
                return Err("the input's clock went back, and the output keeps it".to_string());
            }
            (true, _, _) => at,
            (false, true, Some(last)) => {
                // It goes on a frame after where it was.
                let on = last + 1i64.rescale(Rational(1, 30), self.base).max(1);
                self.shift = Some(on - at);
                on
            }
            (false, _, _) => at + *self.shift.get_or_insert(self.starts - at),
        };
        self.last[stream] = Some(placed);
        Ok(placed.rescale(self.base, base))
    }
}

/// Which pictures are marked as keyframes.
struct Marks {
    keyframes: Keyframes,
    /// The time of the first picture, once it has come.
    first: Option<i64>,
    /// How many were marked by counting, or the stretch of the clock
    /// the last picture was in.
    counted: i64,
    stretch: Option<i64>,
}

impl Marks {
    fn new(keyframes: Keyframes) -> Marks {
        Marks {
            keyframes,
            first: None,
            counted: 0,
            stretch: None,
        }
    }

    /// Takes a picture at `at_ns`, which the input has as a keyframe or
    /// not. Answers whether it is to be one.
    fn marks(&mut self, at_ns: i64, of_the_source: bool) -> bool {
        let since = at_ns - *self.first.get_or_insert(at_ns);
        match self.keyframes {
            // One that was to be found out and was not is the input's.
            Keyframes::Source | Keyframes::Found { .. } => of_the_source,
            Keyframes::Counted => {
                let due = since >= self.counted * GRID_NS;
                self.counted += i64::from(due);
                due
            }
            Keyframes::Clock { began_ms } => {
                // The pictures' own times are the input's clock where
                // the first of them is about when the conversion was
                // told it begins, and then each is where it says: the
                // first to be encoded need not be the one the input
                // began with. Times that are some other clock's are
                // counted on from the time that was told.
                let began_ns = began_ms as i64 * 1_000_000;
                let first = at_ns - since;
                let on_the_clock = match (first - began_ns).abs() < NEAR_NS {
                    true => at_ns,
                    false => began_ns + since,
                };
                let stretch = (on_the_clock + EARLY_NS) / GRID_NS;
                let begins = self.stretch.is_some_and(|last| stretch > last);
                self.stretch = Some(stretch);
                begins
            }
        }
    }
}

/// One stream of the output.
struct Slot {
    /// Whether the output is to have it. A stream that never showed
    /// itself stops being wanted when the output begins without it.
    wanted: bool,
    /// What it is, once that is known.
    described: Option<codec::Parameters>,
    /// The language it is in, where the input said.
    language: Option<String>,
    /// Whether it is the input's own, handed on as it is.
    handed_on: bool,
    /// Its number in the output, once the output has begun.
    number: Option<usize>,
    /// The time base it is written in, and the last decoding time
    /// written to it.
    base: Rational,
    last: Option<i64>,
}

/// What the output is written to, and what waits for it to begin.
struct Written {
    output: raw::IoOutput,
    options: Vec<(&'static str, String)>,
    /// Whether the container names codecs its own way, so that what
    /// another called a stream handed on is to be forgotten.
    own_names: bool,
    /// Whether the muxer was told to leave times as they are: one
    /// before zero then has nowhere to be written.
    unmoved: bool,
    /// The picture's place, and then each sound's.
    slots: Vec<Slot>,
    begun: bool,
    /// Frames that came before the output began, each with the stream
    /// it is of and the time base its times are in.
    waiting: Vec<(usize, Rational, Packet)>,
}

impl Written {
    fn new(output: raw::IoOutput, options: Vec<(&'static str, String)>, streams: usize) -> Written {
        let slot = || Slot {
            wanted: true,
            described: None,
            language: None,
            handed_on: false,
            number: None,
            base: MPEG_CLOCK,
            last: None,
        };
        Written {
            output,
            unmoved: options.iter().any(|(name, _)| *name == "avoid_negative_ts"),
            options,
            own_names: false,
            slots: (0..streams).map(|_| slot()).collect(),
            begun: false,
            waiting: Vec::new(),
        }
    }

    /// Says what the stream in `slot` is. The output begins once every
    /// stream of it has been.
    fn describe(&mut self, slot: usize, described: codec::Parameters) -> Result<(), String> {
        self.slots[slot].described = Some(described);
        let all = self
            .slots
            .iter()
            .all(|slot| !slot.wanted || slot.described.is_some());
        if all && !self.begun {
            self.begin()
        } else {
            Ok(())
        }
    }

    fn begin(&mut self) -> Result<(), String> {
        let mut number = 0;
        for slot in &mut self.slots {
            slot.wanted = slot.wanted && slot.described.is_some();
            let Some(described) = slot.described.clone().filter(|_| slot.wanted) else {
                continue;
            };
            let mut stream = self
                .output
                .add_stream(encoder::find(codec::Id::None))
                .map_err(said("the output could not be given a stream"))?;
            stream.set_parameters(described);
            if slot.handed_on && self.own_names {
                raw::forget_tag(&mut stream);
            }
            if let Some(language) = &slot.language {
                let mut named = Dictionary::new();
                named.set("language", language);
                stream.set_metadata(named);
            }
            slot.number = Some(number);
            number += 1;
        }
        let mut options = Dictionary::new();
        for (name, value) in &self.options {
            options.set(name, value);
        }
        self.output
            .write_header_with(options)
            .map_err(said("the output could not be begun"))?;
        for slot in &mut self.slots {
            let stream = slot.number.and_then(|number| self.output.stream(number));
            if let Some(stream) = stream {
                slot.base = stream.time_base();
            }
        }
        self.begun = true;
        for (slot, base, packet) in core::mem::take(&mut self.waiting) {
            self.write(slot, base, packet)?;
        }
        Ok(())
    }

    /// Takes a frame of the stream in `slot` whose times are in ticks
    /// of `base`.
    fn take(&mut self, slot: usize, base: Rational, packet: Packet) -> Result<(), String> {
        if self.begun {
            return self.write(slot, base, packet);
        }
        self.waiting.push((slot, base, packet));
        let some = self.slots.iter().any(|slot| slot.described.is_some());
        if self.waiting.len() > WAITING && some {
            return self.begin();
        }
        Ok(())
    }

    fn write(&mut self, slot: usize, base: Rational, mut packet: Packet) -> Result<(), String> {
        let stream = &mut self.slots[slot];
        let Some(number) = stream.number else {
            return Ok(());
        };
        packet.rescale_ts(base, stream.base);
        // An encoder's first frame is what it needs before the sound
        // begins, and is timed before it: before zero, when the input's
        // clock begins there and is kept. A fragment's time has no sign,
        // and that frame would be written as the end of time.
        if self.unmoved && packet.dts().or(packet.pts()).is_some_and(|at| at < 0) {
            return Ok(());
        }
        packet.set_stream(number);
        packet.set_position(-1);
        // What is written has to go forward, whatever the input did.
        if let (Some(at), Some(last)) = (packet.dts(), stream.last)
            && at <= last
        {
            packet.set_dts(Some(last + 1));
            packet.set_pts(packet.pts().map(|shown| shown.max(last + 1)));
        }
        stream.last = packet.dts().or(stream.last);
        packet
            .write_interleaved(&mut self.output)
            .map_err(said("the output could not be written"))
    }

    fn end(mut self) -> Result<(), String> {
        if !self.begun {
            if self.slots.iter().all(|slot| slot.described.is_none()) {
                return Err("the input ended before it had shown anything".to_string());
            }
            self.begin()?;
        }
        match self.output.write_trailer() {
            // A muxer may answer with how much it wrote, which the
            // bindings take for an error that has no name.
            Ok(()) | Err(Error::Other { errno: ..0 }) => Ok(()),
            Err(why) => Err(format!("the output could not be ended: {why}")),
        }
    }
}

/// The output, for the one step that is writing to it now.
fn held(written: &Mutex<Written>) -> MutexGuard<'_, Written> {
    written.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A stream of the input handed on as it is.
struct HandedOn {
    /// Its stream in the input, the time base of that, and its place in
    /// the output.
    index: usize,
    base: Rational,
    slot: usize,
    described: codec::Parameters,
}

impl HandedOn {
    fn of(stream: &format::stream::Stream, slot: usize) -> HandedOn {
        HandedOn {
            index: stream.index(),
            base: stream.time_base(),
            slot,
            described: stream.parameters().clone(),
        }
    }

    /// Takes a frame of the input and writes it where it belongs on the
    /// output's clock.
    fn take(
        &self,
        mut packet: Packet,
        timeline: &mut Timeline,
        written: &Mutex<Written>,
    ) -> Result<(), String> {
        let Some(at) = packet.dts().or(packet.pts()) else {
            return Ok(());
        };
        let moved = timeline.place(self.slot, at, self.base)? - at;
        packet.set_pts(packet.pts().map(|shown| shown + moved));
        packet.set_dts(packet.dts().map(|decoded| decoded + moved));
        held(written).take(self.slot, self.base, packet)
    }
}

/// What a decoded picture is, as far as a filter graph has to be made
/// for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shape {
    width: u32,
    height: u32,
    format: format::Pixel,
}

/// The picture, in the three steps it goes through: decoded, filtered
/// and encoded. Each has a thread of its own and hands on to the next,
/// so that a picture is being encoded while the one after it is being
/// filtered: one after the other on one thread, a conversion goes at
/// the speed of the three added up.
struct Steps {
    decoded: Decoded,
    filtered: Filtered,
    encoded: EncodedPicture,
}

/// The picture's stream of the input, decoded.
struct Decoded {
    /// Its stream in the input, and the time base of that.
    index: usize,
    base: Rational,
    /// How many pictures a second there are, as the input says.
    rate: Rational,
    decoder: decoder::Video,
    /// The time the next picture is taken to have when it has none.
    next: Option<i64>,
}

/// The filters decoded pictures go through.
struct Filtered {
    encoding: Encoding,
    base: Rational,
    /// How many pictures a second go in, and when that is more than
    /// there may be, how many come out.
    rate: Rational,
    capped: Option<Rational>,
    /// The filters, made for the pictures as they are now.
    graph: Option<(Shape, filter::Graph)>,
    /// The size pictures first came out at, which is the one the
    /// encoder was begun with.
    size: Option<(u32, u32)>,
    /// How the pictures that come out are laid out, by the filters'
    /// name for it: as the encoder that was found takes them.
    format: &'static str,
    /// What their width and height are whole multiples of, where the
    /// encoder that was found takes no other.
    multiples: Option<u32>,
}

/// A filtered picture, and the time base its time is in.
type Ready = (frame::Video, Rational);

/// The encoder filtered pictures are given to.
struct EncodedPicture {
    encoding: Encoding,
    keep_clock: bool,
    /// Whether the container wants the encoder's description up front.
    described_first: bool,
    /// How many pictures a second there are: what the input states,
    /// until the first of them have come and say how far apart they are.
    rate: Rational,
    /// The first pictures, kept until there are enough of them to say
    /// that; `None` once they have, and where the rate is nothing an
    /// input stated.
    first: Option<Vec<Ready>>,
    /// The encoder, and the time base it was begun with.
    encoder: Option<(encoder::Video, Rational)>,
    /// The time of the last picture given to the encoder.
    last: Option<i64>,
    marks: Marks,
    /// The system's own encoder that was found to open, when one was:
    /// tried before FFmpeg's own.
    by: Option<&'static str>,
}

impl Steps {
    fn of(
        encoding: &Encoding,
        keep_clock: bool,
        described_first: bool,
        stream: &format::stream::Stream,
    ) -> Result<Steps, String> {
        // Where keyframes go for an input whose codec nobody said: found
        // out here, where the input's picture is known.
        let mut encoding = encoding.clone();
        if let Keyframes::Found { began_ms } = encoding.keyframes {
            let same = stream.parameters().id().name() == encoding.codec;
            encoding.keyframes = match same {
                true => Keyframes::Source,
                false => Keyframes::Clock { began_ms },
            };
        }
        let encoding = &encoding;
        // The system's own decoder of the picture's codec, where the
        // libraries have one and it opens: a television decodes a
        // broadcast in hardware, and FFmpeg's own decoder would do it on
        // a processor that has other things to do.
        let own = stream.parameters().id().name();
        let mut systems = system_decoders(own).iter().filter(|_| encoding.system);
        let by_the_system = systems.find_map(|name| {
            let found = decoder::find_by_name(name)?;
            let context = codec::Context::from_parameters(stream.parameters()).ok()?;
            let opened = quietly(|| context.decoder().open_as(found).ok()?.video().ok())?;
            told(&format!("the picture is decoded by `{name}`"));
            Some(opened)
        });
        let decoder = match by_the_system {
            Some(decoder) => decoder,
            None => {
                let mut context = codec::Context::from_parameters(stream.parameters())
                    .map_err(said("the picture's decoder could not be made"))?;
                // As many threads as there are processors, a frame each.
                context.set_threading(threading::Config::kind(threading::Type::Frame));
                context
                    .decoder()
                    .video()
                    .map_err(said("the picture cannot be decoded"))?
            }
        };
        let stated = |rate: Rational| rate.numerator() > 0 && rate.denominator() > 0;
        let rate = [stream.avg_frame_rate(), stream.rate()]
            .into_iter()
            .find(|rate| stated(*rate))
            .unwrap_or(Rational(30, 1));
        let most = encoding
            .max_fps_milli
            .map(|milli| Rational(milli as i32, 1000));
        let capped = most.filter(|most| f64::from(rate) > f64::from(*most));
        let base = stream.time_base();
        let by = system_encoder(encoding, keep_clock, described_first);
        Ok(Steps {
            decoded: Decoded {
                index: stream.index(),
                base,
                rate,
                decoder,
                next: None,
            },
            filtered: Filtered {
                encoding: encoding.clone(),
                base,
                rate,
                capped,
                graph: None,
                size: None,
                format: format_for(by),
                multiples: multiples_for(by),
            },
            encoded: EncodedPicture::new(
                encoding,
                keep_clock,
                described_first,
                capped.unwrap_or(rate),
                (true, by),
            ),
        })
    }
}

/// What a step that found the next one gone says: the next one is the
/// one that says why.
const NEXT_STOPPED: &str = "the step after stopped";

impl Decoded {
    /// Takes a frame of the input, or with `None` the end of it, and
    /// hands on the pictures that come of it.
    fn take(
        &mut self,
        packet: Option<&Packet>,
        timeline: &mut Timeline,
        on: &SyncSender<frame::Video>,
    ) -> Result<(), String> {
        // A frame the decoder refuses is one a broadcast damaged: the
        // next one that decodes is gone on from.
        let _ = match packet {
            Some(packet) => self.decoder.send_packet(packet),
            None => self.decoder.send_eof(),
        };
        loop {
            let mut decoded = frame::Video::empty();
            if self.decoder.receive_frame(&mut decoded).is_err() {
                return Ok(());
            }
            let Some(at) = decoded.timestamp().or(self.next) else {
                continue;
            };
            self.next = Some(at + 1i64.rescale(self.rate.invert(), self.base).max(1));
            decoded.set_pts(Some(timeline.place(PICTURE, at, self.base)?));
            on.send(decoded).map_err(|_| NEXT_STOPPED.to_string())?;
        }
    }
}

impl Filtered {
    /// Filters every picture that comes, until no more do.
    fn run(mut self, from: Receiver<frame::Video>, on: SyncSender<Ready>) -> Result<(), String> {
        for decoded in from {
            self.filter(&decoded)?;
            self.hand_on(&on)?;
        }
        if let Some((_, graph)) = &mut self.graph {
            let _ = source(graph)?.source().flush();
        }
        self.hand_on(&on)
    }

    /// Gives a decoded picture to the filters, which are made anew when
    /// it is not as the last was.
    fn filter(&mut self, decoded: &frame::Video) -> Result<(), String> {
        let shape = Shape {
            width: decoded.width(),
            height: decoded.height(),
            format: decoded.format(),
        };
        if self.graph.as_ref().is_none_or(|(made, _)| *made != shape) {
            self.graph = Some((shape, self.graph_for(decoded, shape)?));
        }
        let (_, graph) = self.graph.as_mut().expect("it was just made");
        source(graph)?
            .source()
            .add(decoded)
            .map_err(said("a picture could not be filtered"))
    }

    fn graph_for(&self, decoded: &frame::Video, shape: Shape) -> Result<filter::Graph, String> {
        let format = shape
            .format
            .descriptor()
            .ok_or("the picture has no format")?;
        let shown = decoded.aspect_ratio();
        let from = format!(
            "video_size={}x{}:pix_fmt={}:time_base={}/{}:pixel_aspect={}/{}:frame_rate={}/{}",
            shape.width,
            shape.height,
            format.name(),
            self.base.numerator(),
            self.base.denominator(),
            shown.numerator(),
            shown.denominator().max(1),
            self.rate.numerator(),
            self.rate.denominator(),
        );
        let mut filters = Vec::new();
        if self.encoding.deinterlace {
            filters.push(DEINTERLACE.to_string());
        }
        match self.size {
            // An encoder has one size: pictures that change theirs are
            // brought to the one it was begun with.
            Some((width, height)) => filters.push(format!("scale=w={width}:h={height}")),
            None => {
                let most = (self.encoding.max_width, self.encoding.max_height);
                filters.extend(match self.multiples {
                    Some(of) => fitted_to_multiples("scale", (shape.width, shape.height), most, of),
                    None => scaled("scale", most.0, most.1),
                });
            }
        }
        if let Some(most) = self.capped {
            filters.push(format!("fps={}/{}", most.numerator(), most.denominator()));
        }
        filters.push(format!("format={}", self.format));
        graph("buffer", &from, "buffersink", &filters.join(","))
            .map_err(said("the picture's filters could not be made"))
    }

    /// Hands on every picture the filters have ready.
    fn hand_on(&mut self, on: &SyncSender<Ready>) -> Result<(), String> {
        let Some((_, graph)) = &mut self.graph else {
            return Ok(());
        };
        let base = sink(graph)?.sink().time_base();
        loop {
            // A frame of its own each time: the filters write over the
            // one they are handed without letting go of what it held.
            let mut filtered = frame::Video::empty();
            if sink(graph)?.sink().frame(&mut filtered).is_err() {
                return Ok(());
            }
            self.size
                .get_or_insert((filtered.width(), filtered.height()));
            on.send((filtered, base))
                .map_err(|_| NEXT_STOPPED.to_string())?;
        }
    }
}

/// What the pictures an encoder is opened for are like.
struct Like {
    width: u32,
    height: u32,
    format: format::Pixel,
    aspect: Rational,
    /// The time base their times are in, and how many a second come.
    base: Rational,
    rate: Rational,
}

/// How pictures are laid out for the encoder that was found. Android's
/// takes the two colours together in one plane, which is how a device's
/// memory has them: given each in its own it encodes them out of place.
/// The others take each in its own, and `libx264` either.
fn format_for(by: Option<&str>) -> &'static str {
    match by {
        Some(name) if name.ends_with("_mediacodec") => "nv12",
        _ => "yuv420p",
    }
}

/// What the width and the height of a picture have to be whole
/// multiples of for the encoder that was found. Android's wants
/// sixteen: FFmpeg gives it a larger picture otherwise and has what
/// comes out say where the picture ends, which it does by reading every
/// frame, and a device's encoder may write what it cannot read.
fn multiples_for(by: Option<&str>) -> Option<u32> {
    by.filter(|name| name.ends_with("_mediacodec")).map(|_| 16)
}

/// The system's own encoder of `encoding`'s codec, where its codecs are
/// tried, the libraries have one and it opens: the first that does,
/// for a picture of a usual size. Opening it is what proves it is
/// there: a build has the encoders of a system whether or not the
/// machine has the hardware.
fn system_encoder(
    encoding: &Encoding,
    keep_clock: bool,
    described_first: bool,
) -> Option<&'static str> {
    if !encoding.system {
        return None;
    }
    let like = |name: &str| Like {
        width: 1280,
        height: 720,
        format: match format_for(Some(name)) {
            "nv12" => format::Pixel::NV12,
            _ => format::Pixel::YUV420P,
        },
        aspect: Rational(1, 1),
        base: MPEG_CLOCK,
        rate: Rational(30, 1),
    };
    let names = system_encoders(&encoding.codec).iter().copied();
    names.into_iter().find(|name| {
        encoder::find_by_name(name).is_some_and(|codec| {
            let by_these = (encoding, keep_clock, described_first);
            quietly(|| opened(name, codec, &like(name), by_these)).is_ok()
        })
    })
}

/// Opens the encoder `name` for pictures like `like`.
fn opened(
    name: &str,
    codec: ffmpeg::Codec,
    like: &Like,
    (encoding, keep_clock, described_first): (&Encoding, bool, bool),
) -> Result<encoder::Video, String> {
    let failed = said("the picture's encoder could not be made");
    let mut encoder = codec::Context::new_with_codec(codec)
        .encoder()
        .video()
        .map_err(&failed)?;
    encoder.set_width(like.width);
    encoder.set_height(like.height);
    encoder.set_format(like.format);
    encoder.set_aspect_ratio(like.aspect);
    encoder.set_time_base(like.base);
    encoder.set_frame_rate(Some(like.rate));
    if described_first {
        encoder.set_flags(codec::Flags::GLOBAL_HEADER);
    }
    let pictures_in = |seconds: f64| (f64::from(like.rate) * seconds).round().max(1.0) as u32;
    if name.ends_with("_mediacodec") {
        // Android's encoder begins a picture a decoder can begin at by
        // its own count, in whole seconds, and not where it is told: two
        // seconds, which is how long a segment is.
        encoder.set_gop(pictures_in(2.0));
    } else if name.ends_with("_videotoolbox") || name.ends_with("_mf") {
        // Apple's and Windows' begin one where they are told, and
        // unless told how seldom, every few pictures besides.
        encoder.set_gop(pictures_in(UNASKED));
    }
    let mut options = Dictionary::new();
    options.set("threads", "auto");
    match name {
        "libx264" => {
            options.set("preset", &encoding.preset);
            options.set("tune", "zerolatency");
        }
        "libx265" => {
            options.set("preset", &encoding.preset);
            options.set("tune", "zerolatency");
            // A picture marked as one a decoder can begin at is made
            // one it can begin at from nothing.
            options.set("forced-idr", "1");
            // It says what it did on standard error unless told not to,
            // and that is where errors are looked for.
            options.set("x265-params", "log-level=error");
        }
        // The fastest presets of SVT-AV1; real time needs them.
        "libsvtav1" => options.set("preset", "10"),
        // It drops pictures to keep to its rate unless told not to.
        "libopenh264" => options.set("allow_skip_frames", "0"),
        // The system's own: each as soon as it has a picture, with none
        // held back to look ahead, and a picture marked as one a
        // decoder can begin at made one.
        _ if name.ends_with("_nvenc") => {
            options.set("preset", "p3");
            options.set("tune", "ll");
            options.set("forced-idr", "1");
        }
        _ if name.ends_with("_videotoolbox") => {
            options.set("realtime", "1");
            options.set("allow_sw", "1");
        }
        // Through the NDK: a host has no Java machine to ask.
        _ if name.ends_with("_mediacodec") => options.set("ndk_codec", "1"),
        // Windows' makes the plainest H.264 there is unless asked for
        // another: the high profile, by its number.
        "h264_mf" => options.set("profile", "100"),
        _ => {}
    }
    // FFmpeg's own, asked for no bitrate, encode to a quality. The
    // system's take a bitrate, and with none are given 200 kbit/s
    // whatever the picture: they are given one for its size.
    let systems = system_encoders(&encoding.codec).contains(&name);
    let unasked = systems.then(|| bitrate_for(&encoding.codec, like));
    if let Some(video) = encoding.kbps.or(unasked) {
        options.set("b", &format!("{video}k"));
        options.set("maxrate", &format!("{video}k"));
        options.set("bufsize", &format!("{}k", video * 2));
    }
    if keep_clock {
        // No keyframe of the encoder's own, where the picture changes:
        // a smaller size of the same picture need not see the change at
        // the same frame.
        options.set("sc_threshold", "0");
    }
    encoder.open_with(options).map_err(&failed)
}

impl EncodedPicture {
    fn new(
        encoding: &Encoding,
        keep_clock: bool,
        described_first: bool,
        rate: Rational,
        (stated, by): (bool, Option<&'static str>),
    ) -> EncodedPicture {
        EncodedPicture {
            encoding: encoding.clone(),
            keep_clock,
            described_first,
            rate,
            first: stated.then(Vec::new),
            encoder: None,
            last: None,
            marks: Marks::new(encoding.keyframes),
            by,
        }
    }

    /// Encodes every picture that comes, until no more do, and writes
    /// what comes of them.
    fn run(mut self, from: Receiver<Ready>, written: &Mutex<Written>) -> Result<(), String> {
        for (filtered, base) in from {
            self.encode(filtered, base, written)?;
        }
        // Fewer pictures than the rate is told by: at the one stated.
        self.begin(written)?;
        if let Some((encoder, _)) = &mut self.encoder {
            let _ = encoder.send_eof();
        }
        self.write(written)
    }

    fn encode(
        &mut self,
        filtered: frame::Video,
        base: Rational,
        written: &Mutex<Written>,
    ) -> Result<(), String> {
        let Some(first) = &mut self.first else {
            return self.give(filtered, base, written);
        };
        first.push((filtered, base));
        match first.len() < TOLD_BY {
            true => Ok(()),
            false => self.begin(written),
        }
    }

    /// Encodes the pictures kept so far, at the rate they came at.
    fn begin(&mut self, written: &Mutex<Written>) -> Result<(), String> {
        let Some(first) = self.first.take() else {
            return Ok(());
        };
        let times: Vec<i64> = first
            .iter()
            .filter_map(|(picture, base)| picture.pts().map(|at| at.rescale(*base, NANOSECONDS)))
            .collect();
        self.rate = rate_of(self.rate, &times);
        for (filtered, base) in first {
            self.give(filtered, base, written)?;
        }
        Ok(())
    }

    /// Gives the encoder a picture, beginning it with the first.
    fn give(
        &mut self,
        mut filtered: frame::Video,
        base: Rational,
        written: &Mutex<Written>,
    ) -> Result<(), String> {
        if self.encoder.is_none() {
            let encoder = self.encoder_for(&filtered, base)?;
            held(written).describe(PICTURE, codec::Parameters::from(&encoder))?;
            self.encoder = Some((encoder, base));
        }
        let counted = self.encoder.as_ref().expect("it was just made").1;
        let Some(at) = filtered.pts().map(|at| at.rescale(base, counted)) else {
            return Ok(());
        };
        // An encoder takes pictures in order, each after the last.
        if self.last.is_some_and(|last| at <= last) {
            return Ok(());
        }
        self.last = Some(at);
        let marked = self
            .marks
            .marks(at.rescale(counted, NANOSECONDS), filtered.is_key());
        filtered.set_pts(Some(at));
        filtered.set_kind(match marked {
            true => picture::Type::I,
            false => picture::Type::None,
        });
        // An encoder of the system's takes a picture when it has room
        // for one, which it has once what it made is taken from it: told
        // to try again, that is done, for as long as a picture may wait.
        let until = std::time::Instant::now() + FULL_FOR;
        loop {
            let (encoder, _) = self.encoder.as_mut().expect("it was just made");
            match encoder.send_frame(&filtered) {
                Ok(()) => break,
                Err(Error::Other { errno: EAGAIN }) if std::time::Instant::now() < until => {
                    self.write(written)?;
                    std::thread::sleep(core::time::Duration::from_millis(2));
                }
                Err(failed) => return Err(said("a picture could not be encoded")(failed)),
            }
        }
        self.write(written)
    }

    /// The encoder for pictures like `filtered`: the system's own that
    /// was found to open, where one was, and else FFmpeg's.
    fn encoder_for(
        &self,
        filtered: &frame::Video,
        base: Rational,
    ) -> Result<encoder::Video, String> {
        let own = own_encoder(&self.encoding.codec).unwrap_or_default();
        let mut why = format!("FFmpeg's libraries here have no `{own}` encoder");
        let like = Like {
            width: filtered.width(),
            height: filtered.height(),
            format: filtered.format(),
            aspect: filtered.aspect_ratio(),
            base,
            rate: self.rate,
        };
        for name in self.by.into_iter().chain([own]) {
            let Some(codec) = encoder::find_by_name(name) else {
                continue;
            };
            let by_these = (&self.encoding, self.keep_clock, self.described_first);
            // Only FFmpeg's own, the last, is one whose failing is said.
            let opened = match name == own {
                true => opened(name, codec, &like, by_these),
                false => quietly(|| opened(name, codec, &like, by_these)),
            };
            match opened {
                Ok(encoder) => {
                    told(&format!("the picture is encoded by `{name}`"));
                    return Ok(encoder);
                }
                // One the system has for no picture like this after
                // all: FFmpeg's own is tried.
                Err(failed) => why = failed,
            }
        }
        Err(why)
    }

    /// Hands on every frame the encoder has ready.
    fn write(&mut self, written: &Mutex<Written>) -> Result<(), String> {
        let Some((encoder, counted)) = &mut self.encoder else {
            return Ok(());
        };
        loop {
            let mut packet = Packet::empty();
            if encoder.receive_packet(&mut packet).is_err() {
                return Ok(());
            }
            held(written).take(PICTURE, *counted, packet)?;
        }
    }
}

/// The bitrate, in kbit/s, a picture like `like` is given when none is
/// asked for: three bits a second for each pixel of H.264 at thirty
/// pictures a second (2.8 Mbit/s at 720p, 6.2 at 1080p), more for more
/// pictures by the root of how many more, and less for the codecs that
/// need less.
fn bitrate_for(codec: &str, like: &Like) -> u32 {
    let pixels = f64::from(like.width) * f64::from(like.height);
    let faster = (f64::from(like.rate) / 30.0).max(0.25).sqrt();
    let needs = match codec {
        video::HEVC => 0.6,
        video::AV1 => 0.5,
        _ => 1.0,
    };
    ((pixels * 3.0 * faster * needs / 1000.0).round() as u32).max(300)
}

/// How many seconds a system's encoder may go before it begins a
/// picture a decoder can begin at without being told to: well past
/// where it is told to.
const UNASKED: f64 = 10.0;

/// How long an encoder may say it has no room for a picture before
/// that is the conversion's end.
const FULL_FOR: core::time::Duration = core::time::Duration::from_secs(5);

/// How many of an input's first pictures say how often they come.
const TOLD_BY: usize = 3;

/// The rates pictures are broadcast and filmed at.
const USUAL: [Rational; 8] = [
    Rational(24_000, 1001),
    Rational(24, 1),
    Rational(25, 1),
    Rational(30_000, 1001),
    Rational(30, 1),
    Rational(50, 1),
    Rational(60_000, 1001),
    Rational(60, 1),
];

/// How many pictures a second an input has, by the times of its first
/// ones in nanoseconds. What it states is kept while they come about
/// that often. An input read from its middle may state how many fields
/// there are, or how its clock ticks, and an encoder told that many
/// pictures gives each the bits of a part of one. Then it is the usual
/// rate nearest how far apart they are, or just that.
fn rate_of(stated: Rational, times: &[i64]) -> Rational {
    let apart = times
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .filter(|apart| *apart > 0)
        .min();
    let Some(apart) = apart else {
        return stated;
    };
    let come = 1e9 / apart as f64;
    let said = f64::from(stated);
    if said > 0.0 && come / said < 1.5 && said / come < 1.5 {
        return stated;
    }
    let off = |usual: &Rational| (f64::from(*usual) / come - 1.0).abs();
    USUAL
        .iter()
        .min_by(|one, other| off(one).total_cmp(&off(other)))
        .filter(|usual| off(usual) < 0.02)
        .copied()
        .unwrap_or_else(|| {
            let microseconds = (apart / 1000).clamp(1, i64::from(i32::MAX)) as i32;
            Rational(1_000_000, microseconds).reduce()
        })
}

/// A picture made for an input that has none: black, at the size and
/// the rate a station is given, for as long as there is sound.
struct Made {
    graph: filter::Graph,
    /// The time base the pictures are made in: one tick a picture.
    counted: Rational,
    /// The encoder, until the conversion's thread for it takes it.
    encoded: Option<EncodedPicture>,
    /// Where on the output's clock the first one is, once there has
    /// been sound, and how many were made.
    began: Option<i64>,
    pictures: i64,
}

impl Made {
    fn new(encoding: &Encoding, keep_clock: bool, described_first: bool) -> Result<Made, String> {
        let (width, height, rate) = BLANK;
        let black = format!("c=black:s={width}x{height}:r={rate}");
        let by = system_encoder(encoding, keep_clock, described_first);
        let laid_out = format!("format={}", format_for(by));
        let found = |name: &str| filter::find(name).ok_or(Error::FilterNotFound);
        let made = (|| {
            let mut graph = filter::Graph::new();
            graph.add(&found("color")?, "in", &black)?;
            graph.add(&found("buffersink")?, "out", "")?;
            graph.output("in", 0)?.input("out", 0)?.parse(&laid_out)?;
            graph.validate()?;
            Ok::<_, Error>(graph)
        })();
        let rate = Rational(rate as i32, 1);
        Ok(Made {
            graph: made.map_err(said("a blank picture could not be made"))?,
            counted: rate.invert(),
            encoded: Some(EncodedPicture::new(
                encoding,
                keep_clock,
                described_first,
                rate,
                (false, by),
            )),
            began: None,
            pictures: 0,
        })
    }

    /// Makes the pictures there are to be up to `at` on the output's
    /// clock, in ticks of `base`, and hands them to the encoder.
    fn up_to(&mut self, at: i64, base: Rational, on: &SyncSender<Ready>) -> Result<(), String> {
        let began = *self.began.get_or_insert(at);
        loop {
            let due = began + self.pictures.rescale(self.counted, base);
            if due > at {
                return Ok(());
            }
            let mut made = frame::Video::empty();
            sink(&mut self.graph)?
                .sink()
                .frame(&mut made)
                .map_err(said("a blank picture could not be made"))?;
            made.set_pts(Some(due));
            self.pictures += 1;
            on.send((made, base))
                .map_err(|_| NEXT_STOPPED.to_string())?;
        }
    }
}

/// What decoded sound is, as far as a filter graph has to be made for
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sounding {
    rate: u32,
    channels: u16,
    layout: u64,
    format: format::Sample,
}

/// One sound of the input: handed on, or decoded and encoded.
struct Heard {
    /// Its stream in the input, the time base of that, and its place in
    /// the output.
    index: usize,
    base: Rational,
    slot: usize,
    /// The language the input says it is in.
    language: Option<String>,
    how: How,
}

enum How {
    /// As it is, which is this.
    AsItIs(codec::Parameters),
    /// As it is but for how it is framed: AAC as it is broadcast, each
    /// frame under a header that says what it is, into a container that
    /// is told once. This is what the stream is but for that, and
    /// whether the output has been told yet.
    Unframed(codec::Parameters, bool),
    Encoded(Box<EncodedSound>),
}

/// What an AAC frame as it is broadcast (ADTS) says of itself: how long
/// its header is, and what a container that is told once is told (the
/// two bytes of an AudioSpecificConfig). `None` for what is not such a
/// frame, or one whose channels only a longer description gives.
fn unframed(frame: &[u8]) -> Option<(usize, [u8; 2])> {
    let synced = frame.len() > 7 && frame[0] == 0xff && frame[1] & 0xf6 == 0xf0;
    if !synced {
        return None;
    }
    let object = u16::from(frame[2] >> 6) + 1;
    let rate = u16::from(frame[2] >> 2) & 0xf;
    let channels = u16::from(frame[2] & 1) << 2 | u16::from(frame[3] >> 6);
    if channels == 0 || rate > 12 {
        return None;
    }
    // Two bytes more when the frame carries a check of itself.
    let header = if frame[1] & 1 == 1 { 7 } else { 9 };
    let told = object << 11 | rate << 7 | channels << 3;
    (frame.len() > header).then_some((header, told.to_be_bytes()))
}

struct EncodedSound {
    /// FFmpeg's name for the encoder, and its bitrate.
    name: &'static str,
    kbps: u32,
    /// At most this many channels.
    channels: Option<u16>,
    described_first: bool,
    decoder: decoder::Audio,
    /// The filters, made for the sound as it is now.
    graph: Option<(Sounding, filter::Graph)>,
    /// The time base the filters hand sound on in.
    filtered: Rational,
    encoder: Option<encoder::Audio>,
    /// The time the next sound is taken to have when it has none.
    next: Option<i64>,
}

impl Heard {
    fn of(
        sound: &Sound,
        described_first: bool,
        stream: &format::stream::Stream,
        slot: usize,
    ) -> Result<Heard, String> {
        let how = match sound {
            Sound::AsItIs => {
                let described = stream.parameters().clone();
                let framed = described.id() == codec::Id::AAC && !raw::described(&described);
                match framed && described_first {
                    true => How::Unframed(described, false),
                    false => How::AsItIs(described),
                }
            }
            Sound::Encoded {
                codec,
                kbps,
                channels,
            } => {
                let decoder = codec::Context::from_parameters(stream.parameters())
                    .and_then(|context| context.decoder().audio())
                    .map_err(said("the sound cannot be decoded"))?;
                How::Encoded(Box::new(EncodedSound {
                    name: audio_encoder(codec).ok_or("there is no encoder for the sound")?,
                    kbps: *kbps,
                    channels: *channels,
                    described_first,
                    decoder,
                    graph: None,
                    filtered: stream.time_base(),
                    encoder: None,
                    next: None,
                }))
            }
        };
        Ok(Heard {
            index: stream.index(),
            base: stream.time_base(),
            slot,
            language: stream.metadata().get("language").map(str::to_string),
            how,
        })
    }

    /// Takes a frame of the input, or with `None` the end of it.
    fn take(
        &mut self,
        packet: Option<Packet>,
        timeline: &mut Timeline,
        written: &Mutex<Written>,
    ) -> Result<(), String> {
        let (base, slot) = (self.base, self.slot);
        match (&mut self.how, packet) {
            (How::AsItIs(_) | How::Unframed(..), None) => Ok(()),
            (How::Unframed(described, told), Some(packet)) => {
                let Some(at) = packet.dts().or(packet.pts()) else {
                    return Ok(());
                };
                let Some((header, what)) = packet.data().and_then(unframed) else {
                    // Not a frame: a broadcast's damage, passed over.
                    return Ok(());
                };
                if !*told {
                    let mut described = described.clone();
                    raw::describe(&mut described, &what)?;
                    held(written).describe(slot, described)?;
                    *told = true;
                }
                let moved = timeline.place(slot, at, base)? - at;
                let frame = packet
                    .data()
                    .map(|frame| &frame[header..])
                    .unwrap_or_default();
                let mut bare = Packet::copy(frame);
                bare.set_pts(packet.pts().map(|shown| shown + moved));
                bare.set_dts(packet.dts().map(|decoded| decoded + moved));
                bare.set_duration(packet.duration());
                bare.set_flags(packet.flags());
                held(written).take(slot, base, bare)
            }
            (How::AsItIs(_), Some(mut packet)) => {
                let Some(at) = packet.dts().or(packet.pts()) else {
                    return Ok(());
                };
                let moved = timeline.place(slot, at, base)? - at;
                packet.set_pts(packet.pts().map(|shown| shown + moved));
                packet.set_dts(packet.dts().map(|decoded| decoded + moved));
                held(written).take(slot, base, packet)
            }
            (How::Encoded(encoded), packet) => encoded.take(packet, base, slot, timeline, written),
        }
    }
}

impl EncodedSound {
    fn take(
        &mut self,
        packet: Option<Packet>,
        base: Rational,
        slot: usize,
        timeline: &mut Timeline,
        written: &Mutex<Written>,
    ) -> Result<(), String> {
        let ended = packet.is_none();
        let _ = match packet {
            Some(packet) => self.decoder.send_packet(&packet),
            None => self.decoder.send_eof(),
        };
        let mut decoded = frame::Audio::empty();
        while self.decoder.receive_frame(&mut decoded).is_ok() {
            if decoded.rate() == 0 || decoded.samples() == 0 {
                continue;
            }
            let Some(at) = decoded.timestamp().or(self.next) else {
                continue;
            };
            let lasts =
                (decoded.samples() as i64).rescale(Rational(1, decoded.rate() as i32), base);
            self.next = Some(at + lasts.max(1));
            let at = timeline.place(slot, at, base)?;
            // The filters count in samples.
            let counted = Rational(1, decoded.rate() as i32);
            decoded.set_pts(Some(at.rescale(base, counted)));
            self.filter(&decoded)?;
            self.encode(slot, written)?;
        }
        if ended {
            if let Some((_, graph)) = &mut self.graph {
                let _ = source(graph)?.source().flush();
            }
            self.encode(slot, written)?;
            if let Some(encoder) = &mut self.encoder {
                let _ = encoder.send_eof();
            }
            self.write(slot, written)?;
        }
        Ok(())
    }

    /// Gives decoded sound to the filters, which are made anew when it
    /// is not as the last was: a broadcast goes from surround to stereo
    /// and back between a programme and what interrupts it.
    fn filter(&mut self, decoded: &frame::Audio) -> Result<(), String> {
        let sounding = Sounding {
            rate: decoded.rate(),
            channels: decoded.channels(),
            layout: decoded.channel_layout().bits(),
            format: decoded.format(),
        };
        if self.encoder.is_none() {
            self.encoder = Some(self.encoder_for(sounding)?);
        }
        if self
            .graph
            .as_ref()
            .is_none_or(|(made, _)| *made != sounding)
        {
            let encoder = self.encoder.as_ref().expect("it was just made");
            let mut graph = graph_for(sounding, encoder)?;
            if encoder.frame_size() > 0 {
                sink(&mut graph)?
                    .sink()
                    .set_frame_size(encoder.frame_size());
            }
            self.filtered = sink(&mut graph)?.sink().time_base();
            self.graph = Some((sounding, graph));
        }
        let (_, graph) = self.graph.as_mut().expect("it was just made");
        source(graph)?
            .source()
            .add(decoded)
            .map_err(said("sound could not be filtered"))
    }

    /// The encoder for sound that begins as `sounding`: in the first
    /// sample format the encoder has, at the sound's own rate where the
    /// encoder takes it, and laid out as the sound is where the encoder
    /// has a usual layout of as many channels.
    fn encoder_for(&self, sounding: Sounding) -> Result<encoder::Audio, String> {
        let name = self.name;
        let codec = encoder::find_by_name(name)
            .ok_or_else(|| format!("FFmpeg's libraries here have no `{name}` encoder"))?;
        let failed = said("the sound's encoder could not be made");
        let takes = codec.audio().map_err(&failed)?;
        let format = takes.formats().and_then(|mut formats| formats.next());
        let rates: Vec<i32> = takes.rates().into_iter().flatten().collect();
        let own = sounding.rate as i32;
        let rate = match rates.as_slice() {
            [] => own,
            rates if rates.contains(&own) => own,
            rates if rates.contains(&48_000) => 48_000,
            rates => rates[0],
        };
        let has: Vec<u64> = takes
            .channel_layouts()
            .into_iter()
            .flatten()
            .map(|layout| layout.bits())
            .collect();
        let most = self
            .channels
            .unwrap_or(sounding.channels)
            .min(sounding.channels.max(1));
        let layout = layouts_for(most)
            .into_iter()
            .find(|layout| has.is_empty() || has.contains(&layout.bits()))
            .unwrap_or(ChannelLayout::STEREO);
        let mut encoder = codec::Context::new_with_codec(codec)
            .encoder()
            .audio()
            .map_err(&failed)?;
        encoder.set_rate(rate);
        encoder.set_channel_layout(layout);
        encoder.set_format(format.unwrap_or(format::Sample::F32(format::sample::Type::Planar)));
        encoder.set_bit_rate(self.kbps as usize * 1000);
        encoder.set_time_base(Rational(1, rate));
        if self.described_first {
            encoder.set_flags(codec::Flags::GLOBAL_HEADER);
        }
        encoder.open_as(codec).map_err(&failed)
    }

    /// Encodes all the sound the filters have ready.
    fn encode(&mut self, slot: usize, written: &Mutex<Written>) -> Result<(), String> {
        loop {
            let (Some((_, graph)), Some(encoder)) = (&mut self.graph, &mut self.encoder) else {
                return Ok(());
            };
            // A frame of its own each time: the filters write over the
            // one they are handed without letting go of what it held.
            let mut filtered = frame::Audio::empty();
            if sink(graph)?.sink().frame(&mut filtered).is_err() {
                return Ok(());
            }
            let counted = Rational(1, encoder.rate() as i32);
            let at = filtered.pts().map(|at| at.rescale(self.filtered, counted));
            filtered.set_pts(at);
            let mut output = held(written);
            if output.slots[slot].described.is_none() {
                output.describe(slot, codec::Parameters::from(&*encoder))?;
            }
            drop(output);
            encoder
                .send_frame(&filtered)
                .map_err(said("sound could not be encoded"))?;
            self.write(slot, written)?;
        }
    }

    /// Hands on every frame the encoder has ready.
    fn write(&mut self, slot: usize, written: &Mutex<Written>) -> Result<(), String> {
        let Some(encoder) = &mut self.encoder else {
            return Ok(());
        };
        let counted = Rational(1, encoder.rate() as i32);
        loop {
            let mut packet = Packet::empty();
            if encoder.receive_packet(&mut packet).is_err() {
                return Ok(());
            }
            held(written).take(slot, counted, packet)?;
        }
    }
}

/// The layouts sound of so many channels may be encoded with, the one
/// wanted first and then what it is brought down to.
///
/// Broadcast surround comes with its side channels named as such, which
/// AAC can only write as a layout of its own that many decoders refuse.
/// Naming them as the usual surround costs nothing and is a layout every
/// decoder knows. Anything there is no usual layout for becomes stereo.
fn layouts_for(channels: u16) -> Vec<ChannelLayout> {
    let surround = [
        ChannelLayout::_5POINT1_BACK,
        ChannelLayout::_5POINT1,
        ChannelLayout::STEREO,
    ];
    match channels {
        1 => vec![ChannelLayout::MONO, ChannelLayout::STEREO],
        6 => surround.to_vec(),
        8 => [ChannelLayout::_7POINT1]
            .into_iter()
            .chain(surround)
            .collect(),
        _ => vec![ChannelLayout::STEREO, ChannelLayout::MONO],
    }
}

/// The filters that bring `sounding` to what `encoder` takes.
fn graph_for(sounding: Sounding, encoder: &encoder::Audio) -> Result<filter::Graph, String> {
    let laid_out = match sounding.layout {
        0 => format!("channels={}", sounding.channels),
        layout => format!("channel_layout=0x{layout:x}"),
    };
    let from = format!(
        "time_base=1/{rate}:sample_rate={rate}:sample_fmt={}:{laid_out}",
        sounding.format.name(),
        rate = sounding.rate,
    );
    let filters = format!(
        "aformat=sample_fmts={}:sample_rates={}:channel_layouts=0x{:x}",
        encoder.format().name(),
        encoder.rate(),
        encoder.channel_layout().bits(),
    );
    graph("abuffer", &from, "abuffersink", &filters)
        .map_err(said("the sound's filters could not be made"))
}

/// A graph of `filters` between a `source` described by `from` and a
/// `sink`.
fn graph(source: &str, from: &str, sink: &str, filters: &str) -> Result<filter::Graph, Error> {
    let found = |name: &str| filter::find(name).ok_or(Error::FilterNotFound);
    let mut graph = filter::Graph::new();
    graph.add(&found(source)?, "in", from)?;
    graph.add(&found(sink)?, "out", "")?;
    graph.output("in", 0)?.input("out", 0)?.parse(filters)?;
    graph.validate()?;
    Ok(graph)
}

/// Where a graph is given frames.
fn source(graph: &mut filter::Graph) -> Result<filter::Context, String> {
    graph
        .get("in")
        .ok_or_else(|| "the filters have no way in".to_string())
}

/// Where a graph is asked for frames.
fn sink(graph: &mut filter::Graph) -> Result<filter::Context, String> {
    graph
        .get("out")
        .ok_or_else(|| "the filters have no way out".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_with_no_bitrate_asked_is_given_one_for_its_size() {
        let like = |width, height, rate| Like {
            width,
            height,
            format: format::Pixel::NV12,
            aspect: Rational(1, 1),
            base: MPEG_CLOCK,
            rate,
        };
        let half_hd = bitrate_for(video::H264, &like(1280, 720, Rational(30, 1)));
        let full_hd = bitrate_for(video::H264, &like(1920, 1080, Rational(30, 1)));
        assert_eq!(half_hd, 2765);
        assert_eq!(full_hd, 6221);
        // Twice the pictures are not twice the bits.
        let fast = bitrate_for(video::H264, &like(1280, 720, Rational(60, 1)));
        assert!(fast > half_hd && fast < half_hd * 2, "{fast}");
        assert!(bitrate_for(video::HEVC, &like(1920, 1080, Rational(30, 1))) < full_hd);
        // A picture however small has enough to be one.
        assert_eq!(
            bitrate_for(video::H264, &like(160, 90, Rational(5, 1))),
            300
        );
    }
    use crate::arguments::Hardware;
    use crate::media::StreamInfo;

    /// The first sound's place among the streams of the output.
    const SOUND: usize = PICTURE + 1;

    fn broadcast() -> StreamInfo {
        StreamInfo {
            container: Some(container::MPEG_TS.to_string()),
            video_codec: Some(video::MPEG2.to_string()),
            audio_codec: Some(audio::AC3.to_string()),
            ..StreamInfo::default()
        }
    }

    fn mobile() -> ProcessSpec {
        ProcessSpec {
            input: broadcast(),
            video_codec: Some(video::H264.to_string()),
            audio_codec: Some(audio::AAC.to_string()),
            max_height: Some(720),
            max_bitrate_kbps: Some(3000),
            deinterlace: true,
            ..ProcessSpec::default()
        }
    }

    /// `mobile` with something about it changed.
    fn asked(change: fn(&mut ProcessSpec)) -> ProcessSpec {
        let mut spec = mobile();
        change(&mut spec);
        spec
    }

    /// The picture's encoding `mobile` asks for.
    fn encoding() -> Encoding {
        let settings = Settings::default();
        Encoding {
            codec: video::H264.to_string(),
            deinterlace: true,
            max_width: None,
            max_height: Some(720),
            max_fps_milli: None,
            kbps: Some(3000 - settings.audio_kbps),
            preset: settings.preset,
            keyframes: Keyframes::Counted,
            system: true,
        }
    }

    #[test]
    fn a_broadcast_to_h264_and_aac_in_a_transport_stream_is_made_here() {
        let settings = Settings::default();
        let made = Conversion::of(&mobile(), &settings).expect("the libraries make it");
        let aac = Sound::Encoded {
            codec: audio::AAC.to_string(),
            kbps: settings.audio_kbps,
            channels: None,
        };
        assert_eq!(
            made,
            Conversion {
                container: container::MPEG_TS.to_string(),
                picture: Picture::Encoded(encoding()),
                sound: aac.clone(),
                every_sound: false,
                keep_clock: false,
                fragment_ms: None,
                tracks: Tracks::default(),
            }
        );
        assert_eq!(
            made.encoders(),
            [own_encoder("h264").expect("an encoder of H.264"), "aac"]
        );
        // Sound that is not asked to be anything else is handed on.
        let handed_on = asked(|spec| spec.audio_codec = None);
        let made = Conversion::of(&handed_on, &settings).expect("the libraries make it");
        assert_eq!(made.sound, Sound::AsItIs);
        // And so is a picture, where only the sound is to be another.
        let sound_only = ProcessSpec {
            input: broadcast(),
            audio_codec: Some(audio::AAC.to_string()),
            ..ProcessSpec::default()
        };
        let made = Conversion::of(&sound_only, &settings).expect("the libraries make it");
        assert_eq!((made.picture, made.sound), (Picture::AsItIs, aac));
        // On the clock, told where it begins.
        let clocked = asked(|spec| {
            spec.keep_clock = Some(true);
            spec.starts_at_ms = Some(86_400_250);
        });
        let made = Conversion::of(&clocked, &settings).expect("the libraries make it");
        let by_the_clock = Keyframes::Clock {
            began_ms: 86_400_250,
        };
        assert!(made.keep_clock);
        assert!(
            matches!(made.picture, Picture::Encoded(Encoding { keyframes, .. }) if keyframes == by_the_clock)
        );
        // Every sound track, into a transport stream.
        let every_sound = Settings {
            every_sound: true,
            ..Settings::default()
        };
        assert!(
            Conversion::of(&mobile(), &every_sound)
                .expect("made")
                .every_sound
        );
    }

    #[test]
    fn other_containers_codecs_and_no_picture_are_made_here_too() {
        let settings = Settings::default();
        let made = |spec: ProcessSpec| Conversion::of(&spec, &settings).expect("made here");
        // A fragmented MP4, cut at keyframes, on the clock or not.
        let boxed = made(asked(|spec| {
            spec.container = Some(container::MP4.to_string())
        }));
        assert_eq!(boxed.container, container::MP4);
        assert_eq!(
            boxed.muxer_options(),
            [(
                "movflags",
                "frag_keyframe+empty_moov+default_base_moof".to_string()
            )]
        );
        let on_the_clock = made(asked(|spec| {
            spec.container = Some(container::MP4.to_string());
            spec.keep_clock = Some(true);
        }));
        assert_eq!(
            on_the_clock.muxer_options(),
            [
                (
                    "movflags",
                    "frag_keyframe+empty_moov+default_base_moof+frag_discont".to_string()
                ),
                ("avoid_negative_ts", "disabled".to_string()),
            ]
        );
        // Another picture, other sound, fewer pictures.
        let other = made(asked(|spec| {
            spec.container = Some(container::MATROSKA.to_string());
            spec.video_codec = Some(video::HEVC.to_string());
            spec.audio_codec = Some(audio::OPUS.to_string());
            spec.max_fps_milli = Some(25_000);
        }));
        assert_eq!(
            other.encoders(),
            [own_encoder("hevc").expect("an encoder of HEVC"), "libopus"]
        );
        assert!(matches!(
            &other.picture,
            Picture::Encoded(Encoding {
                max_fps_milli: Some(25_000),
                ..
            })
        ));
        // The sound alone: of a broadcast, as it is streamed, and of a
        // station into what a television takes.
        let alone = made(asked(|spec| {
            spec.video = Some(false);
            spec.container = Some(container::ADTS.to_string());
        }));
        assert_eq!(
            (alone.picture.clone(), alone.encoders()),
            (Picture::None, vec!["aac"])
        );
        let station = ProcessSpec {
            input: StreamInfo {
                container: Some(container::MP3.to_string()),
                audio_codec: Some(audio::MP3.to_string()),
                has_video: Some(false),
                ..StreamInfo::default()
            },
            audio_codec: Some(audio::AAC.to_string()),
            ..ProcessSpec::default()
        };
        let streamed = made(station.clone());
        assert_eq!(
            (streamed.container.as_str(), streamed.picture),
            (container::ADTS, Picture::None)
        );
        let boxed = made(ProcessSpec {
            container: Some(container::MP4.to_string()),
            ..station.clone()
        });
        assert!(
            boxed
                .muxer_options()
                .contains(&("frag_duration", "1000000".to_string()))
        );
        // Asked for shorter fragments, with a picture or without: said
        // to the muxer, and to a worker in its words.
        let short = made(ProcessSpec {
            container: Some(container::MP4.to_string()),
            fragment_ms: Some(500),
            ..mobile()
        });
        assert_eq!(short.fragment_ms, Some(500));
        assert!(
            short
                .muxer_options()
                .contains(&("frag_duration", "500000".to_string()))
        );
        assert!(short.words().contains(&"fragment=500".to_string()));
        assert_eq!(Conversion::from_words(short.words()), Ok(short));
        let whole = made(ProcessSpec {
            container: Some(container::MP4.to_string()),
            ..mobile()
        });
        assert!(
            whole
                .muxer_options()
                .iter()
                .all(|(name, _)| *name != "frag_duration")
        );
        assert!(
            whole
                .words()
                .iter()
                .all(|word| !word.starts_with("fragment="))
        );
        // A picture made for a station, counted and never by an input's
        // keyframes, which it has none of.
        let with_a_picture = made(ProcessSpec {
            video: Some(true),
            keep_clock: Some(true),
            ..station
        });
        assert_eq!(with_a_picture.container, container::MPEG_TS);
        assert!(matches!(
            &with_a_picture.picture,
            Picture::Blank(Encoding { codec, keyframes: Keyframes::Counted, .. }) if codec == video::H264
        ));
    }

    #[test]
    fn a_stream_is_handed_on_into_any_container_that_holds_more_than_one_kind() {
        let settings = Settings::default();
        let remuxed = ProcessSpec {
            input: broadcast(),
            container: Some(container::MATROSKA.to_string()),
            ..ProcessSpec::default()
        };
        let made = Conversion::of(&remuxed, &settings).expect("made here");
        assert!(made.encoders().is_empty());
        assert_eq!((made.picture, made.sound), (Picture::AsItIs, Sound::AsItIs));
        let boxed = asked(|spec| {
            spec.audio_codec = None;
            spec.container = Some(container::MP4.to_string());
        });
        let made = Conversion::of(&boxed, &settings).expect("made here");
        assert_eq!(
            (made.container.as_str(), made.sound),
            (container::MP4, Sound::AsItIs)
        );
        // But the sound alone is streamed framed by an encoder.
        let streamed = ProcessSpec {
            input: broadcast(),
            container: Some(container::ADTS.to_string()),
            video: Some(false),
            ..ProcessSpec::default()
        };
        assert_eq!(Conversion::of(&streamed, &settings), None);
    }

    #[test]
    fn an_aac_frame_as_it_is_broadcast_says_what_a_container_is_told_once() {
        // AAC-LC, 48 kHz, two channels, no check of itself: a header of
        // seven bytes, and `0x11 0x90` for a container.
        let frame = [0xff, 0xf1, 0x4c, 0x80, 0x01, 0x7f, 0xfc, 0x21, 0x10];
        assert_eq!(unframed(&frame), Some((7, [0x11, 0x90])));
        // With a check, two bytes more.
        let checked = [0xff, 0xf0, 0x4c, 0x80, 0x01, 0xbf, 0xfc, 0, 0, 0x21, 0x10];
        assert_eq!(unframed(&checked), Some((9, [0x11, 0x90])));
        // 44.1 kHz and six channels.
        let surround = [0xff, 0xf1, 0x51, 0x80, 0x01, 0x7f, 0xfc, 0x21];
        assert_eq!(unframed(&surround), Some((7, [0x12, 0x30])));
        // What is not a frame, a frame of nothing, and channels that
        // only a longer description gives.
        assert_eq!(unframed(&[0x47, 0x40, 0x00, 0x10, 0, 0, 0, 0]), None);
        assert_eq!(unframed(&frame[..7]), None);
        assert_eq!(
            unframed(&[0xff, 0xf1, 0x4c, 0x00, 0x01, 0x7f, 0xfc, 0x21]),
            None
        );
    }

    /// Sound encoded here and written as it is broadcast, then handed on
    /// into MP4: what it is called is forgotten, and what it is is
    /// written into its description, by the one module that is unsafe.
    /// Needs the libraries and no program.
    #[test]
    fn sound_framed_as_it_is_broadcast_is_handed_on_into_mp4_described_once() {
        started().expect("the libraries start");
        let scratch = std::env::temp_dir().join(format!("cibucan-raw-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).expect("a directory");
        let (framed, boxed) = (scratch.join("sound.aac"), scratch.join("sound.mp4"));
        let path = |file: &std::path::Path| file.to_string_lossy().into_owned();

        // Two seconds of silence, as AAC under headers.
        let codec = encoder::find(codec::Id::AAC).expect("an AAC encoder");
        let mut encoder = codec::Context::new_with_codec(codec)
            .encoder()
            .audio()
            .expect("an encoder");
        encoder.set_rate(48_000);
        encoder.set_channel_layout(ChannelLayout::STEREO);
        encoder.set_format(format::Sample::F32(format::sample::Type::Planar));
        encoder.set_bit_rate(96_000);
        encoder.set_time_base(Rational(1, 48_000));
        let mut encoder = encoder.open_as(codec).expect("it opens");
        let mut written = format::output_as(&path(&framed), "adts").expect("a file");
        written
            .add_stream(encoder::find(codec::Id::None))
            .expect("a stream")
            .set_parameters(codec::Parameters::from(&encoder));
        written.write_header().expect("begun");
        let mut drain = |encoder: &mut encoder::Audio| {
            let mut packet = Packet::empty();
            while encoder.receive_packet(&mut packet).is_ok() {
                packet.set_stream(0);
                packet.write_interleaved(&mut written).expect("written");
            }
        };
        for frame_number in 0..94i64 {
            let mut silence = frame::Audio::new(encoder.format(), 1024, ChannelLayout::STEREO);
            silence.set_rate(48_000);
            silence.set_pts(Some(frame_number * 1024));
            for plane in 0..2 {
                silence.plane_mut::<f32>(plane).fill(0.0);
            }
            encoder.send_frame(&silence).expect("taken");
            drain(&mut encoder);
        }
        encoder.send_eof().expect("ended");
        drain(&mut encoder);
        written.write_trailer().expect("ended");
        drop(written);

        let conversion = Conversion {
            container: container::MP4.to_string(),
            picture: Picture::None,
            sound: Sound::AsItIs,
            every_sound: false,
            keep_clock: false,
            fragment_ms: None,
            tracks: Tracks::default(),
        };
        conversion
            .run(
                std::fs::File::open(path(&framed)).expect("the input"),
                std::fs::File::create(path(&boxed)).expect("the output"),
            )
            .expect("handed on");

        let read = format::input(&path(&boxed)).expect("an MP4");
        let sound = read.streams().next().expect("one stream");
        assert_eq!(sound.parameters().id(), codec::Id::AAC);
        assert!(
            raw::described(&sound.parameters()),
            "described once, up front"
        );
        let mut read = read;
        let frames = read.packets().count();
        assert!((90..=96).contains(&frames), "{frames} frames of 94");
        // And the frames are bare: none begins as a header does.
        let mut read = format::input(&path(&boxed)).expect("an MP4");
        let headed = read
            .packets()
            .filter(|(_, packet)| packet.data().and_then(unframed).is_some())
            .count();
        assert_eq!(headed, 0);
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn what_the_libraries_do_not_make_here_is_left_to_the_command() {
        let settings = Settings::default();
        let not_made = |spec: ProcessSpec, settings: &Settings, what: &str| {
            assert_eq!(Conversion::of(&spec, settings), None, "{what}");
        };
        // The clock, kept where it cannot be.
        not_made(
            asked(|spec| {
                spec.container = Some(container::MATROSKA.to_string());
                spec.keep_clock = Some(true);
            }),
            &settings,
            "the clock in Matroska",
        );
        // A container that holds one kind of sound, asked for another.
        not_made(
            asked(|spec| {
                spec.video = Some(false);
                spec.container = Some(container::MP3.to_string());
            }),
            &settings,
            "AAC as an MP3 stream",
        );
        not_made(
            asked(|spec| spec.container = Some(container::HLS.to_string())),
            &settings,
            "what is not one stream",
        );
        let on_a_device = Settings {
            hardware: Some(Hardware {
                api: crate::hardware::Api::Vaapi,
                device: Some("/dev/dri/renderD128".to_string()),
            }),
            ..Settings::default()
        };
        not_made(mobile(), &on_a_device, "a graphics device");
    }

    #[test]
    fn a_conversion_is_read_back_from_the_words_it_was_written_as() {
        let settings = Settings::default();
        let plain = Conversion::of(&mobile(), &settings).expect("made here");
        assert_eq!(
            plain.words(),
            [
                "to=mpegts",
                "picture=h264",
                "preset=veryfast",
                "height=720",
                "video=2840",
                "deinterlace=yes",
                "codecs=system",
                "sound=aac:160"
            ]
        );
        // With the system's own codecs left alone, nothing is said of
        // them.
        let processor = Settings {
            system: false,
            ..Settings::default()
        };
        let own = Conversion::of(&mobile(), &processor).expect("made here");
        assert!(!own.words().iter().any(|word| word.starts_with("codecs")));
        assert_eq!(Conversion::from_words(own.words()), Ok(own.clone()));
        assert_eq!(
            Conversion::from_words(["to=mpegts", "picture=h264", "codecs=mine"].map(String::from))
                .expect_err("no such codecs"),
            "`codecs=mine` names no codecs there are"
        );
        // What this machine's libraries have of the system's is there to
        // be asked for and is no reason to refuse: with none that opens,
        // FFmpeg's own encoder is what a conversion comes to.
        assert!(plain.can_be_made() && own.can_be_made());
        let every = Conversion {
            container: container::MP4.to_string(),
            picture: Picture::Encoded(Encoding {
                max_width: Some(1280),
                max_fps_milli: Some(29_970),
                deinterlace: false,
                keyframes: Keyframes::Clock {
                    began_ms: 8_000_000_123,
                },
                ..encoding()
            }),
            every_sound: true,
            keep_clock: true,
            ..plain.clone()
        };
        let handed_on = Conversion {
            picture: Picture::AsItIs,
            sound: Sound::AsItIs,
            ..plain.clone()
        };
        let made = Conversion {
            picture: Picture::Blank(Encoding {
                codec: video::HEVC.to_string(),
                keyframes: Keyframes::Source,
                ..encoding()
            }),
            ..plain.clone()
        };
        let alone = Conversion {
            container: container::MP3.to_string(),
            picture: Picture::None,
            sound: Sound::Encoded {
                codec: audio::MP3.to_string(),
                kbps: 128,
                channels: None,
            },
            ..plain.clone()
        };
        let found = Conversion {
            picture: Picture::Encoded(Encoding {
                keyframes: Keyframes::Found {
                    began_ms: 51_673_002,
                },
                ..encoding()
            }),
            keep_clock: true,
            ..plain.clone()
        };
        assert!(
            found
                .words()
                .contains(&"keyframes=found:51673002".to_string())
        );
        for conversion in [plain, every, handed_on, made, alone, found] {
            assert_eq!(
                Conversion::from_words(conversion.words()),
                Ok(conversion.clone()),
                "{:?}",
                conversion.words()
            );
        }
        let refused = |words: &[&str]| {
            Conversion::from_words(words.iter().map(|word| word.to_string()))
                .expect_err("not a conversion")
        };
        assert_eq!(
            refused(&["height=tall"]),
            "`height=tall` does not give a number"
        );
        assert_eq!(
            refused(&["keyframes=often"]),
            "`keyframes=often` does not give a time"
        );
        assert_eq!(
            refused(&["to=hls"]),
            "`to=hls` is not a container written here"
        );
        assert_eq!(
            refused(&["picture=theora"]),
            "`picture=theora` names no picture encoded here"
        );
        assert_eq!(
            refused(&["sound=aac"]),
            "`sound=aac` names no sound encoded here"
        );
        assert_eq!(refused(&["-i"]), "`-i` is not something a conversion has");
    }

    #[test]
    fn the_rate_an_input_states_is_kept_only_while_its_pictures_come_that_often() {
        // Times of pictures so many nanoseconds apart, from wherever.
        let every = |apart: i64| {
            [
                7_000_000_000,
                7_000_000_000 + apart,
                7_000_000_000 + 2 * apart,
            ]
        };
        let ntsc = Rational(30_000, 1001);
        // As stated: kept as it was said, whatever is nearest.
        assert_eq!(rate_of(ntsc, &every(33_366_667)), ntsc);
        assert_eq!(
            rate_of(Rational(30, 1), &every(33_366_667)),
            Rational(30, 1)
        );
        // A film in a broadcast, every other picture shown longer: no
        // rate comes at one distance, and the one stated is about it.
        let film = Rational(24_000, 1001);
        assert_eq!(rate_of(film, &[0, 33_366_667, 83_416_667]), film);
        // The fields of the pictures counted, or the ticks of the clock.
        assert_eq!(rate_of(Rational(60_000, 1001), &every(33_366_667)), ntsc);
        assert_eq!(rate_of(Rational(90_000, 1), &every(33_366_667)), ntsc);
        assert_eq!(
            rate_of(Rational(90_000, 1), &every(40_000_000)),
            Rational(25, 1)
        );
        // A picture lost between the first two: the nearer two say it.
        assert_eq!(
            rate_of(Rational(90_000, 1), &[0, 66_733_333, 100_100_000]),
            ntsc
        );
        // No rate that is usual: what the distance comes to.
        assert_eq!(
            rate_of(Rational(90_000, 1), &every(100_000_000)),
            Rational(10, 1)
        );
        // Nothing to tell by: as stated.
        assert_eq!(rate_of(ntsc, &[5]), ntsc);
        assert_eq!(rate_of(ntsc, &[5, 5, 5]), ntsc);
    }

    #[test]
    fn keyframes_are_marked_by_counting_by_the_clock_or_where_the_input_has_them() {
        // Thirty pictures a second, less a thousandth: six seconds of them.
        let pictures = || (0..180i64).map(|picture| picture * 33_366_667);
        let marked = |keyframes: Keyframes, began_ns: i64| {
            let mut marks = Marks::new(keyframes);
            pictures()
                .filter(|at| marks.marks(began_ns + at, at % 5 == 0))
                .map(|at| at / 33_366_667)
                .collect::<Vec<_>>()
        };
        // Counted from the first picture, which is one, wherever on a
        // clock that is.
        assert_eq!(marked(Keyframes::Counted, 0), [0, 60, 120]);
        assert_eq!(marked(Keyframes::Counted, 777_000_000), [0, 60, 120]);
        // By the clock, the first picture is at 9.3 seconds of it: the
        // next two seconds begin 0.7, 2.7 and 4.7 seconds on, and the
        // first picture is left to the encoder, which begins with one.
        let clock = Keyframes::Clock { began_ms: 9_300 };
        assert_eq!(marked(clock, 0), [21, 81, 141]);
        // Whatever time the pictures themselves have, the clock is the
        // one the conversion was told.
        assert_eq!(marked(clock, 123_456_789_000), [21, 81, 141]);
        // Pictures on that clock whose first is not the one it was told
        // of, but half a second on: each is where its own time says,
        // and the two seconds still begin where the clock's do.
        assert_eq!(marked(clock, 9_810_000_000), [6, 66, 126]);
        assert_eq!(marked(clock, 9_300_000_000), [21, 81, 141]);
        assert_eq!(marked(Keyframes::Source, 0).len(), 36);
    }

    #[test]
    fn an_output_that_does_not_keep_the_clock_counts_from_its_first_frame_across_a_jump() {
        let base = Rational(1, 90_000);
        let mut timeline = Timeline::new(false, base, 2);
        let mut place = |stream, at| timeline.place(stream, at, base).expect("placed");
        assert_eq!(place(SOUND, 8_000_000), 0);
        assert_eq!(place(PICTURE, 8_090_000), 90_000);
        assert_eq!(place(PICTURE, 8_093_003), 93_003);
        // A little back is frames out of order, and stays so.
        assert_eq!(place(PICTURE, 8_090_000), 90_000);
        assert_eq!(place(PICTURE, 8_096_006), 96_006);
        // The input's clock begins again: the output goes on a frame
        // after where it was, and the sound with it.
        assert_eq!(place(PICTURE, 3_000), 99_006);
        assert_eq!(place(PICTURE, 6_003), 102_009);
        assert_eq!(place(SOUND, 1_500), 97_506);
    }

    #[test]
    fn an_output_told_where_it_begins_puts_its_first_frame_there_whatever_the_inputs_times() {
        let base = Rational(1, 90_000);
        // A Matroska cut at ten minutes, its own times begun again at 0.
        let mut timeline = Timeline::begun(600_000, base, 2);
        assert_eq!(timeline.place(PICTURE, 0, base), Ok(54_000_000));
        assert_eq!(timeline.place(PICTURE, 3_003, base), Ok(54_003_003));
        let thousandths = Rational(1, 1000);
        assert_eq!(timeline.place(SOUND, 21, thousandths), Ok(600_021));
    }

    #[test]
    fn a_conversion_of_a_second_track_from_a_time_is_read_back_from_its_words() {
        let conversion = Conversion {
            tracks: Tracks {
                picture: 1,
                sound: 2,
                began_ms: Some(600_000),
            },
            ..Conversion::from_words(Vec::<String>::new()).expect("the plainest")
        };
        let words = conversion.words();
        assert!(words.contains(&"picture_track=1".to_string()), "{words:?}");
        assert!(words.contains(&"began=600000".to_string()), "{words:?}");
        assert_eq!(Conversion::from_words(words), Ok(conversion));
    }

    #[test]
    fn an_output_that_keeps_the_clock_has_the_inputs_times_and_ends_when_it_goes_back() {
        let base = Rational(1, 90_000);
        let mut timeline = Timeline::new(true, base, 2);
        assert_eq!(timeline.place(PICTURE, 8_090_000, base), Ok(8_090_000));
        // Forward is what a clock does, however far.
        assert_eq!(timeline.place(PICTURE, 98_090_000, base), Ok(98_090_000));
        // In another stream's time base, it is still its own time.
        let samples = Rational(1, 48_000);
        assert_eq!(timeline.place(SOUND, 52_314_667, samples), Ok(52_314_667));
        assert_eq!(
            timeline.place(PICTURE, 3_000, base),
            Err("the input's clock went back, and the output keeps it".to_string())
        );
    }
}
