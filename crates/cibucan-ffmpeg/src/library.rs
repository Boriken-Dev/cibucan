//! A conversion made on FFmpeg's own libraries.
//!
//! A [`Conversion`] is one the libraries make here, with no `ffmpeg`
//! program: a picture decoded, filtered and encoded, or handed on, or
//! made where a station has none; the sound encoded or handed on; and
//! both written as a transport stream, a fragmented MP4, Matroska, or
//! the sound alone as it is streamed. It is a run of the engine's
//! parts, the ones its steps are made of, from a reader to a writer:
//! standard input and output in a program that converts them, or two
//! pipes of this process.
//!
//! Being the one that hands each picture to the encoder is what a
//! command line has no word for: a picture is made a keyframe by being
//! marked as one, and the time it has on the input's clock is the time
//! it is written with.
//!
//! Where it runs is for whoever calls it. On a thread of the host, a
//! decoder that crashes on a damaged stream takes the host with it;
//! in a program of its own it ends that program.

use crate::media::{Codec, ProcessSpec, TranscoderCapabilities, audio, container, video};

use crate::arguments::{
    Keyframes, Settings, VIDEO_FLOOR_KBPS, audio_encoder, blank, chosen_video_encoder,
    encoded_video_codec, keyframes_of, output_container, output_video_codec, pictureless,
    system_encoders, video_encoder,
};
use crate::steps;
use crate::steps::conversion::Stopped;

/// The worker's program, by the name it is installed with.
pub const WORKER: &str = "cibucan-ffmpeg-worker";

/// The same program as an Android package carries it: all a package
/// may run is in its library directory, under a library's name.
pub const PACKED_WORKER: &str = "libcibucan_ffmpeg_worker.so";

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
    steps::has_encoder(encoder)
}

/// What the libraries this process loaded can do, as far as this
/// provider uses them: there is no asking them for everything they
/// have, so each encoder and decoder is asked for by name.
pub fn capabilities() -> Result<TranscoderCapabilities, String> {
    steps::started()?;
    let listed = |media: &str, codec: &str, name: Option<&str>| {
        name.map(|name| Codec {
            name: name.to_string(),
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
        listed(media, codec, Some(name).filter(|name| encodes(name)))
    });
    let decoders = codecs.iter().filter_map(|(media, codec)| {
        listed(
            media,
            codec,
            Some(*codec).filter(|name| steps::has_decoder(name)),
        )
    });
    let (version, license) = steps::build();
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
            license.to_string(),
        )]),
    })
}

/// What a conversion says of itself on standard error, where that is
/// read: which codec it found to use. Nothing in a host, whose
/// standard error is its log.
pub(crate) fn told(what: &str) {
    if SAYS.load(core::sync::atomic::Ordering::Relaxed) {
        eprintln!("{what}");
    }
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
    steps::say(said);
}

/// How a picture is encoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Encoding {
    /// The codec, as the contract names it.
    pub codec: String,
    /// Whether the pictures that say they are two fields are deinterlaced first.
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
    /// Whether the encoder may hold pictures back to look ahead at those
    /// that follow; else each is coded as it comes.
    pub ahead: bool,
    /// Which pictures are keyframes.
    pub keyframes: Keyframes,
    /// Whether the system's own encoder and decoder are tried before
    /// FFmpeg's.
    pub system: bool,
    /// The device it is encoded on, and no other encoder tried; `None`
    /// for the processor.
    pub device: Option<OnDevice>,
}

/// A device a picture is encoded on, by the libraries' names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnDevice {
    /// Its encoder: `h264_mf`, `hevc_nvenc`.
    pub encoder: String,
    /// The kind of device the picture is decoded on, one of
    /// [`steps::DEVICES`], where it decodes too: else it is in memory.
    pub decoder: Option<String>,
    /// Which one of its kind: a render node, an index.
    pub which: Option<String>,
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
    /// Whether encoded pictures keep the dimensions and pixel shape of the first.
    pub keep_size: bool,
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
    /// The time the input's first picture (its first sound, with none)
    /// is shown at, in milliseconds, whatever its own is.
    pub began_ms: Option<u64>,
}

impl Conversion {
    /// The conversion that performs `spec`, when it is one the libraries
    /// make here. What they do not is the command's.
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
            // With an encoder there is a name for.
            let (encoder, on_device) = chosen_video_encoder(spec, &codec, settings)?;
            let device = settings.hardware.as_ref().filter(|_| on_device);
            Some(Encoding {
                device: device.map(|device| OnDevice {
                    encoder: encoder.to_string(),
                    decoder: Some(device.api.hwaccel().to_string()),
                    which: device.device.clone(),
                }),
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
                ahead: spec.whole,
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
            keep_size: spec.keep_size,
            tracks: Tracks {
                picture: spec.picture_track,
                sound: spec.sound_track,
                began_ms,
            },
        })
    }

    /// The encoders the conversion needs, by FFmpeg's names.
    pub fn encoders(&self) -> Vec<&str> {
        let picture = match &self.picture {
            Picture::Encoded(Encoding {
                device: Some(device),
                ..
            }) => Some(device.encoder.as_str()),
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
            Picture::Encoded(Encoding {
                device: Some(device),
                ..
            }) => encodes(&device.encoder),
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
            say("ahead", encoding.ahead.then(|| "yes".to_string()));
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
            if let Some(device) = &encoding.device {
                say("device", Some(device.encoder.clone()));
                say("decoder", device.decoder.clone());
                say("which", device.which.clone());
            }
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
        say("size", self.keep_size.then(|| "first".to_string()));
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
            keep_size: false,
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
            ahead: false,
            keyframes: Keyframes::Counted,
            system: false,
            device: None,
        };
        let mut device = OnDevice {
            encoder: String::new(),
            decoder: None,
            which: None,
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
                "ahead" => encoding.ahead = true,
                "codecs" if value == "system" => encoding.system = true,
                "codecs" => return Err(format!("`{word}` names no codecs there are")),
                "device" => device.encoder = value.to_string(),
                "decoder" if steps::DEVICES.contains(&value) => {
                    device.decoder = Some(value.to_string());
                }
                "decoder" => return Err(format!("`{word}` names no kind of device")),
                "which" => device.which = Some(value.to_string()),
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
                "size" if value == "first" => conversion.keep_size = true,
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
        if !device.encoder.is_empty() {
            let known = |api: crate::hardware::Api| api.encoder(&encoding.codec);
            if !crate::hardware::APIS
                .into_iter()
                .any(|api| known(api) == Some(device.encoder.as_str()))
            {
                return Err(format!(
                    "`device={}` is no device's encoder of `{}`",
                    device.encoder, encoding.codec
                ));
            }
            encoding.device = Some(device);
        }
        match shown {
            (true, false) => conversion.picture = Picture::Encoded(encoding),
            (true, true) => conversion.picture = Picture::Blank(encoding),
            (false, _) => {}
        }
        Ok(conversion)
    }

    /// Converts `input` into `output` until the input is over. Returns
    /// then, or with why it could not go on. The input is read on a
    /// thread of its own, everything else done on the caller's.
    pub fn run(
        &self,
        input: impl std::io::Read + Send + 'static,
        output: impl std::io::Write + Send + 'static,
    ) -> Result<(), String> {
        Ok(steps::conversion::run(self, input, output)?)
    }
}

/// How the worker ends when the input's clock went back where the output keeps it, for who started it to know by
/// more than its words.
pub(crate) const WENT_BACK_EXIT: u8 = 86;

/// What the worker program does: the conversion `words` describe, from
/// standard input to standard output. Why it could not is said on
/// standard error, as the last thing there.
pub fn work<W>(words: W) -> std::process::ExitCode
where
    W: IntoIterator<Item = String>,
{
    say(Said::Errors);
    let went = Conversion::from_words(words)
        .map_err(Stopped::Failed)
        .and_then(|conversion| {
            steps::conversion::run(&conversion, std::io::stdin(), std::io::stdout())
        });
    match went {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            match why {
                Stopped::WentBack => std::process::ExitCode::from(WENT_BACK_EXIT),
                Stopped::Failed(_) => std::process::ExitCode::FAILURE,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::arguments::Hardware;
    use crate::media::StreamInfo;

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
            ahead: false,
            keyframes: Keyframes::Counted,
            system: true,
            device: None,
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
                keep_size: false,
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
        // Of the codec asked for already, or of one nobody said, the clock's keyframes are had by asking.
        for input in [Some(video::H264.to_string()), None] {
            let rule = |by_word| {
                let mut spec = clocked.clone();
                spec.input.video_codec = input.clone();
                spec.clock_keyframes = by_word;
                let made = Conversion::of(&spec, &settings).expect("the libraries make it");
                match made.picture {
                    Picture::Encoded(Encoding { keyframes, .. }) => keyframes,
                    other => panic!("{other:?}"),
                }
            };
            assert_ne!(rule(false), by_the_clock);
            assert_eq!(rule(true), by_the_clock);
        }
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
        let on_the_clock = made(asked(|spec| {
            spec.container = Some(container::MP4.to_string());
            spec.keep_clock = Some(true);
        }));
        assert!(on_the_clock.keep_clock);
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
        assert_eq!(boxed.container, container::MP4);
        // Asked for shorter fragments, with a picture or without: said
        // to a worker in its words.
        let short = made(ProcessSpec {
            container: Some(container::MP4.to_string()),
            fragment_ms: Some(500),
            ..mobile()
        });
        assert_eq!(short.fragment_ms, Some(500));
        assert!(short.words().contains(&"fragment=500".to_string()));
        assert_eq!(Conversion::from_words(short.words()), Ok(short));
        let whole = made(ProcessSpec {
            container: Some(container::MP4.to_string()),
            ..mobile()
        });
        assert_eq!(whole.fragment_ms, None);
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

    /// Sound encoded here and written as it is broadcast, then handed on
    /// into MP4: what it is is said once, up front, and its frames are
    /// bare. Needs the libraries and no program.
    #[test]
    fn sound_framed_as_it_is_broadcast_is_handed_on_into_mp4_described_once() {
        use crate::steps::{Library, sample};
        let framed = sample::make(
            &Library::default(),
            &sample::Sample {
                picture: false,
                ..sample::Sample::new("audio/aac", 0, 0)
            },
        )
        .expect("two seconds of sound");
        assert_eq!((framed[0], framed[1] & 0xf6), (0xff, 0xf0), "under headers");
        let conversion = Conversion::from_words(["to=mp4".to_string()]).expect("a conversion");
        let boxed = sample::converted(&conversion, framed).expect("handed on");
        // An `esds` box holds the two bytes of an AAC-LC sound at 48 kHz.
        let at = |what: &[u8]| boxed.windows(what.len()).position(|bytes| bytes == what);
        let said = at(b"esds").expect("described once, up front");
        assert!(said < at(b"mdat").expect("sound"));
        assert!(
            boxed[said..said + 60]
                .windows(2)
                .any(|two| two == [0x11, 0x90])
        );
        let read = sample::probe(&boxed).expect("an MP4");
        assert_eq!(read.len(), 1);
        assert_eq!((read[0].codec.as_str(), read[0].channels), ("aac", 2));
        assert!(
            (90..=96).contains(&read[0].count),
            "{} frames of 94",
            read[0].count
        );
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
    }

    #[test]
    fn a_conversion_on_a_device_is_made_here_with_its_encoder_and_its_decoder() {
        let on_a_device = Settings {
            hardware: Some(Hardware {
                api: crate::hardware::Api::Qsv,
                device: Some("/dev/dri/renderD128".to_string()),
            }),
            ..Settings::default()
        };
        let made = Conversion::of(&mobile(), &on_a_device).expect("made here");
        assert_eq!(made.encoders(), ["h264_qsv", "aac"]);
        let words = made.words();
        for word in [
            "device=h264_qsv",
            "decoder=qsv",
            "which=/dev/dri/renderD128",
        ] {
            assert!(words.contains(&word.to_string()), "{words:?}");
        }
        assert_eq!(Conversion::from_words(words), Ok(made));
        let refused = |words: [&str; 3]| {
            Conversion::from_words(words.map(String::from)).expect_err("not a conversion")
        };
        assert_eq!(
            refused(["to=mpegts", "picture=h264", "device=hevc_mf"]),
            "`device=hevc_mf` is no device's encoder of `h264`"
        );
        assert_eq!(
            refused(["to=mpegts", "picture=h264", "decoder=toaster"]),
            "`decoder=toaster` names no kind of device"
        );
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
                ahead: true,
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
    fn a_conversion_of_a_second_track_from_a_time_is_read_back_from_its_words() {
        let conversion = Conversion {
            keep_size: true,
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
        assert!(words.contains(&"size=first".to_string()), "{words:?}");
        assert_eq!(Conversion::from_words(words), Ok(conversion));
    }
}
