//! A conversion as this provider works on it: containers and codecs by FFmpeg's names, and every field one
//! thing the output is to be. [`ProcessSpec::of`] reads it from the contract's [`Spec`].

use cibucan_media::formats::{Format, codec, known, medium_of};
use cibucan_media::limits::{
    MAX_CHANNELS, MAX_EDGE, MAX_FRAME_RATE, MAX_HEIGHT, MAX_RATE_KBPS, MAX_SAMPLE_RATE, MAX_WIDTH,
    QUALITY,
};
use cibucan_media::{Spec, downmix, formats::medium};

/// Containers, by FFmpeg's muxer names.
pub mod container {
    /// MPEG transport stream.
    pub const MPEG_TS: &str = "mpegts";
    /// HTTP Live Streaming: never one stream, so never written here.
    pub const HLS: &str = "hls";
    /// Fragmented MP4.
    pub const MP4: &str = "mp4";
    /// Matroska.
    pub const MATROSKA: &str = "matroska";
    /// MP3 frames one after another.
    pub const MP3: &str = "mp3";
    /// AAC frames each with its own header.
    pub const ADTS: &str = "adts";
}

/// Picture codecs, by FFmpeg's names.
pub mod video {
    pub use cibucan_media::formats::codec::{AV1, H264, HEVC, MPEG2};
}

/// Sound codecs, by FFmpeg's names.
pub mod audio {
    pub use cibucan_media::formats::codec::{AAC, AC3, AC4, EAC3, MP2, MP3, OPUS};
}

/// What is known of the input. `None` is unknown, never absent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct StreamInfo {
    /// The container, as in [`container`].
    pub container: Option<String>,
    /// The picture's codec.
    pub video_codec: Option<String>,
    /// The sound's codec.
    pub audio_codec: Option<String>,
    /// Picture width in pixels.
    pub width: Option<u32>,
    /// Picture height in pixels.
    pub height: Option<u32>,
    /// The whole stream's rate, in kilobits per second.
    pub bitrate_kbps: Option<u32>,
    /// Pictures a second, in thousandths.
    pub fps_milli: Option<u32>,
    /// Whether the picture is interlaced.
    pub interlaced: Option<bool>,
    /// Whether there is a picture at all.
    pub has_video: Option<bool>,
}

/// One conversion. A field left `None` is copied through as the input has it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct ProcessSpec {
    /// What is written in.
    pub input: StreamInfo,
    /// The container to write.
    pub container: Option<String>,
    /// The picture codec to encode.
    pub video_codec: Option<String>,
    /// The sound codec to encode.
    pub audio_codec: Option<String>,
    /// The widest picture, in pixels.
    pub max_width: Option<u32>,
    /// The tallest picture, in pixels.
    pub max_height: Option<u32>,
    /// The highest rate of the whole output, in kilobits per second.
    pub max_bitrate_kbps: Option<u32>,
    /// The most pictures a second, in thousandths.
    pub max_fps_milli: Option<u32>,
    /// How good the picture is to be, 1 to 100: a constant quality for the encoders that have one.
    pub quality: Option<u32>,
    /// The most channels of sound.
    pub max_channels: Option<u32>,
    /// The highest sample rate of sound, in hertz.
    pub max_sample_rate: Option<u32>,
    /// Whether to make the pictures that say they are two fields progressive; any other is not touched.
    pub deinterlace: bool,
    /// Whether the fields of pictures of two are asked to be kept in H.264 or MPEG-2, the codecs that code them.
    pub keep_fields: bool,
    /// Whether to encode at the first output picture's dimensions throughout.
    pub keep_size: bool,
    /// `Some(false)`: no picture. `Some(true)`: a blank one for an input that has none.
    pub video: Option<bool>,
    /// Whether the output keeps the item's clock.
    pub keep_clock: Option<bool>,
    /// Where on the item's clock the input begins, in milliseconds.
    pub starts_at_ms: Option<u64>,
    /// The longest fragment of a fragmented MP4, in milliseconds.
    pub fragment_ms: Option<u32>,
    /// The picture track taken, from 0 among the input's pictures.
    pub picture_track: u32,
    /// The sound track taken, from 0 among the input's sounds.
    pub sound_track: u32,
    /// Every sound track, where the container carries more than one.
    pub every_sound: Option<bool>,
    /// Whether the input is all there, so an encoder may look ahead.
    pub whole: bool,
    /// Sound mixed down to two channels by ITU-R BS.775.
    pub stereo: bool,
    /// Whether an encoded picture's keyframes go by the kept clock although the input is in the same codec.
    pub clock_keyframes: bool,
}

/// One encoder or decoder of a build.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Codec {
    /// FFmpeg's name for it: `h264_qsv`.
    pub name: String,
    /// `video` or `audio`.
    pub media: String,
    /// The codec it codes, where it could be told.
    pub codec: Option<String>,
    /// The acceleration method it runs on, `None` for the processor.
    pub hwaccel: Option<String>,
}

/// What a build can do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TranscoderCapabilities {
    /// The engine and its version.
    pub engine: String,
    /// The acceleration methods it was built with.
    pub hwaccels: Vec<String>,
    /// Its encoders.
    pub encoders: Vec<Codec>,
    /// Its decoders.
    pub decoders: Vec<Codec>,
    /// What is said of it to whoever uses the host.
    pub notices: Option<Vec<cibucan_media::Notice>>,
}

/// A graphics device's render node, and the methods a build could reach it by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TranscodeDevice {
    /// Its path: `/dev/dri/renderD128`.
    pub id: String,
    /// A name to show.
    pub name: String,
    /// `vaapi`, `qsv`, as the build has them.
    pub hwaccels: Vec<String>,
}

/// The container a format is, by FFmpeg's muxer name.
pub fn container_of(format: &Format) -> Option<&'static str> {
    Some(match format.essence() {
        known::MPEG_TS => container::MPEG_TS,
        known::MP4 | known::AUDIO_MP4 => container::MP4,
        known::MATROSKA | known::AUDIO_MATROSKA | known::WEBM => container::MATROSKA,
        known::MP3 => container::MP3,
        known::ADTS => container::ADTS,
        _ => return None,
    })
}

/// The first codec of `format` coding `of` (`picture` or `sound`).
fn codec_of(format: &Format, of: &str) -> Option<String> {
    format
        .codecs_or_implied()
        .into_iter()
        .find(|family| medium_of(family) == Some(of))
}

/// A limit as the 32 bits FFmpeg's options take, the most there is when it is larger.
fn narrow(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

impl ProcessSpec {
    /// The conversion `spec` asks for: a codec of the output that is the input's and no limit touches is copied.
    ///
    /// # Errors
    ///
    /// Why it is not one: a format that is not, or a container this provider does not read or write.
    pub fn of(spec: &Spec) -> Result<ProcessSpec, String> {
        let from = Format::parse(&spec.from).map_err(|why| format!("`{}`: {why}", spec.from))?;
        let to = Format::parse(&spec.to).map_err(|why| format!("`{}`: {why}", spec.to))?;
        let input_container = match from.essence() {
            "video/*" | "audio/*" => None,
            _ => Some(
                container_of(&from)
                    .ok_or_else(|| format!("`{}` is not read here", from.essence()))?,
            ),
        };
        let output_container =
            container_of(&to).ok_or_else(|| format!("`{}` is not written here", to.essence()))?;
        let stream = spec.stream.clone().unwrap_or_default();
        let limit = |name: &str| spec.limits.get(name).map(narrow);
        let edge = limit(MAX_EDGE);
        let tighter = |one: Option<u32>, other: Option<u32>| match (one, other) {
            (Some(one), Some(other)) => Some(one.min(other)),
            (one, other) => one.or(other),
        };
        let input_picture = codec_of(&from, medium::PICTURE);
        let input_sound = codec_of(&from, medium::SOUND);
        let wanted_picture = codec_of(&to, medium::PICTURE);
        let wanted_sound = codec_of(&to, medium::SOUND);
        // A codec asked for is encoded only when the input has another, or nobody said which.
        let changed = |wanted: Option<String>, had: &Option<String>| {
            wanted.filter(|wanted| Some(wanted) != had.as_ref())
        };
        let has_video = stream.input.has_picture.or_else(|| {
            let typed = from.top() == "audio";
            (typed || input_picture.is_none() && input_sound.is_some()).then_some(false)
        });
        let wants_picture = stream
            .picture
            .or_else(|| (to.top() == "audio").then_some(false));
        let channels = limit(MAX_CHANNELS);
        let stereo = stream.downmix.as_deref() == Some(downmix::STEREO) || channels == Some(2);
        let mut process = ProcessSpec {
            input: StreamInfo {
                container: input_container.map(str::to_string),
                video_codec: input_picture.clone(),
                audio_codec: input_sound.clone(),
                width: stream.input.width,
                height: stream.input.height,
                bitrate_kbps: stream.input.rate_kbps,
                fps_milli: stream.input.frame_rate,
                interlaced: stream.input.interlaced,
                has_video,
            },
            container: (Some(output_container) != input_container)
                .then(|| output_container.to_string()),
            video_codec: changed(wanted_picture, &input_picture),
            audio_codec: changed(wanted_sound, &input_sound),
            max_width: tighter(limit(MAX_WIDTH), edge),
            max_height: tighter(limit(MAX_HEIGHT), edge),
            max_bitrate_kbps: limit(MAX_RATE_KBPS),
            max_fps_milli: limit(MAX_FRAME_RATE),
            quality: limit(QUALITY).filter(|quality| *quality < 100),
            max_channels: channels.filter(|channels| *channels != 2),
            max_sample_rate: limit(MAX_SAMPLE_RATE),
            deinterlace: stream.deinterlace == Some(true),
            keep_fields: false,
            keep_size: stream.keep_size == Some(true),
            video: wants_picture,
            keep_clock: stream.keep_clock,
            starts_at_ms: stream.starts_at_ms,
            fragment_ms: stream.fragment_ms,
            picture_track: stream.picture_track.unwrap_or(0),
            sound_track: stream.sound_track.unwrap_or(0),
            every_sound: stream.every_sound,
            whole: stream.whole == Some(true),
            stereo,
            clock_keyframes: stream.clock_keyframes == Some(true),
        };
        // Sound held to fewer channels or a lower rate is sound encoded: AAC when nothing else was asked.
        let sound_shaped =
            process.stereo || process.max_channels.is_some() || process.max_sample_rate.is_some();
        if sound_shaped && process.audio_codec.is_none() {
            process.audio_codec = Some(input_sound.unwrap_or_else(|| codec::AAC.to_string()));
        }
        if crate::arguments::recodes_video(&process) {
            // MPEG-2's players show fields; those of the other codecs refuse them, or are not told of them. What is
            // said of the input is of all of it, and some of its pictures may be otherwise.
            let codec = crate::arguments::output_video_codec(&process);
            let shown_in_fields = codec == codec::MPEG2;
            process.deinterlace = stream
                .deinterlace
                .unwrap_or(!shown_in_fields || process.input.interlaced != Some(false));
            process.keep_fields = stream.deinterlace == Some(false)
                && matches!(codec.as_str(), codec::H264 | codec::MPEG2)
                && !crate::arguments::blank(&process);
        }
        Ok(process)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cibucan_media::StreamSpec;
    use cibucan_media::limits::Limits;

    fn asked(from: &str, to: &str, limits: Limits, stream: StreamSpec) -> ProcessSpec {
        let spec = Spec {
            from: from.to_string(),
            to: to.to_string(),
            limits,
            stream: Some(stream),
            ..Spec::default()
        };
        ProcessSpec::of(&spec).expect("a conversion")
    }

    #[test]
    fn a_broadcast_held_to_720_lines_is_encoded_and_deinterlaced_and_its_sound_mixed_down() {
        let stream = StreamSpec {
            input: cibucan_media::StreamInfo {
                interlaced: Some(true),
                ..cibucan_media::StreamInfo::default()
            },
            downmix: Some(downmix::STEREO.to_string()),
            sound_track: Some(1),
            ..StreamSpec::default()
        };
        let limits = Limits::new()
            .with(MAX_HEIGHT, 720)
            .with(MAX_RATE_KBPS, 3000);
        let process = asked(
            "video/mp2t; codecs=\"mp4v.61, ac-3\"",
            "video/mp4; codecs=\"avc1, mp4a.40.2\"",
            limits,
            stream,
        );
        assert_eq!(process.input.container.as_deref(), Some(container::MPEG_TS));
        assert_eq!(process.container.as_deref(), Some(container::MP4));
        assert_eq!(process.video_codec.as_deref(), Some(video::H264));
        assert_eq!(process.audio_codec.as_deref(), Some(audio::AAC));
        assert_eq!(
            (process.max_height, process.max_bitrate_kbps),
            (Some(720), Some(3000))
        );
        assert!(process.deinterlace && process.stereo);
        assert_eq!(process.sound_track, 1);
    }

    #[test]
    fn a_picture_is_kept_in_fields_only_when_that_is_asked_or_its_codec_is_shown_in_them() {
        let made = |interlaced, deinterlace, to: &str| {
            let input = cibucan_media::StreamInfo {
                interlaced,
                ..cibucan_media::StreamInfo::default()
            };
            let stream = StreamSpec {
                input,
                deinterlace,
                ..StreamSpec::default()
            };
            let from = "video/mp2t; codecs=\"mp4v.61, mp4a.40.2\"";
            // Held to a height, a picture in the input's own codec is encoded too.
            let limits = Limits::new().with(MAX_HEIGHT, 480);
            asked(from, to, limits, stream).deinterlace
        };
        let every = [Some(true), Some(false), None];
        for tag in ["avc1", "hvc1", "av01", "mp4v.61"] {
            let to = format!("video/mp2t; codecs=\"{tag}, mp4a.40.2\"");
            for said in every {
                assert!(made(said, Some(true), &to), "{tag}, said {said:?}");
                assert!(!made(said, Some(false), &to), "{tag}, said {said:?}");
                let kept = tag == "mp4v.61" && said == Some(false);
                assert_eq!(made(said, None, &to), !kept, "{tag}, said {said:?}");
            }
        }
        // One that is copied is left as it is.
        let copied = asked(
            "video/mp2t; codecs=\"mp4v.61, mp4a.40.2\"",
            "video/mp4; codecs=\"mp4v.61, mp4a.40.2\"",
            Limits::new(),
            StreamSpec::default(),
        );
        assert!(!copied.deinterlace);
    }

    #[test]
    fn a_codec_the_input_has_already_is_copied_and_the_container_alone_changes() {
        let process = asked(
            "video/x-matroska; codecs=\"avc1, mp4a.40.2\"",
            "video/mp2t; codecs=\"avc1, mp4a.40.2\"",
            Limits::new(),
            StreamSpec::default(),
        );
        assert_eq!(process.container.as_deref(), Some(container::MPEG_TS));
        assert_eq!((process.video_codec, process.audio_codec), (None, None));
        assert!(!process.deinterlace && !process.stereo);
    }

    #[test]
    fn the_longest_edge_holds_both_sides_and_two_channels_is_the_stereo_mix() {
        let limits = Limits::new()
            .with(MAX_EDGE, 640)
            .with(MAX_WIDTH, 600)
            .with(MAX_CHANNELS, 2);
        let process = asked("video/mp2t", "video/mp2t", limits, StreamSpec::default());
        assert_eq!(
            (process.max_width, process.max_height),
            (Some(600), Some(640))
        );
        assert!(process.stereo);
        assert_eq!(process.audio_codec.as_deref(), Some(audio::AAC));
    }

    #[test]
    fn what_is_not_read_or_written_here_says_which() {
        let spec = Spec {
            from: "image/png".to_string(),
            to: "video/mp2t".to_string(),
            ..Spec::default()
        };
        assert_eq!(
            ProcessSpec::of(&spec),
            Err("`image/png` is not read here".to_string())
        );
    }
}
