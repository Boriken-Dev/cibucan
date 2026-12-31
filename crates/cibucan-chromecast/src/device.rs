//! Who a device is, and what its model is expected to take.

use alloc::string::String;
use alloc::vec::Vec;

use cibucan::error;
use cibucan::guatiao::library::ProviderError;
use cibucan::guatiao::{Map, Value};
use cibucan::receivers::{Receiver, Shape, Takes, TrackTakes};
use cibucan_media::formats::{codec, known, medium};
use cibucan_media::limits::{MAX_CHANNELS, MAX_FRAME_RATE, MAX_HEIGHT, MAX_WIDTH};

/// The longest name, model or status kept of what a device says.
const TEXT_MOST: usize = 256;

const VIDEO_OUT: u64 = 1 << 0;
const AUDIO_OUT: u64 = 1 << 2;
const GROUP: u64 = 1 << 5;

/// What a device says of itself, from its records or its answer.
pub(crate) struct Said<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub model: &'a str,
    pub capabilities: u64,
    pub busy_with: &'a str,
}

fn text(value: &str) -> Option<String> {
    let value: String = value.chars().filter(|c| !c.is_control()).collect();
    let cut = value
        .char_indices()
        .nth(TEXT_MOST)
        .map_or(value.len(), |(at, _)| at);
    (cut > 0).then(|| value[..cut].into())
}

/// An id in the one form it is compared in: hex written with dashes is the same id without them.
pub(crate) fn normal_id(id: &str) -> Option<String> {
    let compact = id.replace('-', "");
    if compact.len() == 32 && compact.bytes().all(|b| b.is_ascii_hexdigit()) {
        text(&compact.to_ascii_lowercase())
    } else {
        text(id)
    }
}

/// The receiver a device's words make.
pub(crate) fn receiver(said: &Said<'_>, addresses: Vec<String>) -> Result<Receiver, ProviderError> {
    let (Some(id), Some(name)) = (normal_id(said.id), text(said.name)) else {
        return Err(error::bad_value("the device did not say who it is"));
    };
    let model = text(said.model);
    let shape = shape(said.model, said.capabilities);
    let mut facts = Map::new();
    facts.set("capabilities", said.capabilities);
    Ok(Receiver {
        id,
        name,
        takes: takes(said.model, shape.as_ref()),
        model,
        shape,
        addresses,
        busy_with: text(said.busy_with),
        facts,
    })
}

fn shape(model: &str, capabilities: u64) -> Option<Shape> {
    if capabilities & GROUP != 0 || model == "Google Cast Group" {
        Some(Shape::Group)
    } else if capabilities & VIDEO_OUT != 0 {
        Some(Shape::Screen)
    } else if capabilities & AUDIO_OUT != 0 {
        Some(Shape::Speaker)
    } else {
        None
    }
}

type Video = (&'static str, u64, u64, u64);

const HD30: Video = (codec::H264, 1920, 1080, 30_000);
const HD60: Video = (codec::H264, 1920, 1080, 60_000);
const VP8_HD: Video = (codec::VP8, 1920, 1080, 30_000);
const AVC_4K30: Video = (codec::H264, 3840, 2160, 30_000);
const HEVC_4K60: Video = (codec::HEVC, 3840, 2160, 60_000);
const VP9_4K60: Video = (codec::VP9, 3840, 2160, 60_000);

// From https://developers.google.com/cast/docs/media, by the model name a device says. Each row is one combination of
// width, height and frame rate that works.
const MODELS: &[(&[&str], &[Video])] = &[
    // Several generations say only "Chromecast"; the oldest one's limits hold for all of them.
    (
        &["Chromecast"],
        &[
            HD30,
            (codec::H264, 1280, 720, 60_000),
            VP8_HD,
            (codec::VP8, 1280, 720, 60_000),
        ],
    ),
    (
        &["Chromecast Ultra"],
        &[HD60, (codec::VP8, 3840, 2160, 30_000), HEVC_4K60, VP9_4K60],
    ),
    (
        &["Chromecast with Google TV"],
        &[AVC_4K30, HEVC_4K60, VP9_4K60],
    ),
    (
        &["Chromecast HD", "Chromecast with Google TV (HD)"],
        &[HD60],
    ),
    (
        &["Google TV Streamer"],
        &[
            (codec::H264, 3840, 2160, 60_000),
            HEVC_4K60,
            VP9_4K60,
            (codec::AV1, 3840, 2160, 60_000),
        ],
    ),
    (
        &["Google Nest Hub", "Nest Hub"],
        &[
            (codec::H264, 1280, 720, 60_000),
            (codec::VP9, 1280, 720, 60_000),
        ],
    ),
    (
        &["Nest Hub Max", "Google Nest Hub Max"],
        &[
            (codec::H264, 1280, 720, 30_000),
            (codec::VP9, 1280, 720, 30_000),
        ],
    ),
];

/// A screen of a model not listed (a television with Cast built in): what every screen on Google's page takes.
const OTHER_SCREEN: &[Video] = &[HD30, VP8_HD];

fn track(kind: &str, encoding: &str, limits: Map) -> TrackTakes {
    TrackTakes {
        kind: kind.into(),
        encoding: encoding.into(),
        limits,
    }
}

/// AAC of more than two channels is loaded and then fails while it plays (seen on a SHIELD), so it is never offered.
const AAC_CHANNELS: u64 = 2;

fn sound(encodings: &[&str]) -> Vec<TrackTakes> {
    encodings
        .iter()
        .map(|&name| {
            let mut limits = Map::new();
            if name == codec::AAC {
                limits.set(MAX_CHANNELS, AAC_CHANNELS);
            }
            track(medium::SOUND, name, limits)
        })
        .collect()
}

fn with_pictures(video: &[Video], encodings: &[&str], sounds: &[&str]) -> Vec<TrackTakes> {
    video
        .iter()
        .filter(|entry| encodings.contains(&entry.0))
        .map(|&(encoding, width, height, rate)| {
            let limits = [
                (MAX_WIDTH, Value::from(width)),
                (MAX_HEIGHT, Value::from(height)),
                (MAX_FRAME_RATE, Value::from(rate)),
            ]
            .into_iter()
            .collect();
            track(medium::PICTURE, encoding, limits)
        })
        .chain(sound(sounds))
        .collect()
}

fn format(format: &str, piece: Option<&str>, tracks: Vec<TrackTakes>, live: bool) -> Takes {
    Takes {
        format: format.into(),
        piece_format: piece.map(Into::into),
        tracks,
        limits: Map::new(),
        live,
        ends_at: false,
        not_sure: true,
    }
}

/// What a device of this model and shape is expected to take. Every entry is `not_sure`: it is read from the model's
/// name, not asked of the device.
pub(crate) fn takes(model: &str, shape: Option<&Shape>) -> Vec<Takes> {
    let listed = MODELS.iter().find(|(names, _)| names.contains(&model));
    let video = match (listed, shape) {
        (Some((_, video)), _) => video,
        (None, Some(Shape::Screen)) => OTHER_SCREEN,
        (None, _) => &[],
    };
    let mut result = alloc::vec![
        format(known::AUDIO_MP4, None, sound(&[codec::AAC]), false),
        format("audio/mpeg", None, sound(&[codec::MP3]), false),
    ];
    let speaker =
        matches!(shape, Some(Shape::Speaker | Shape::Group)) || model == "Chromecast Audio";
    if speaker {
        let ogg = sound(&[codec::OPUS, codec::VORBIS]);
        result.push(format("audio/ogg", None, ogg, false));
        result.push(format("audio/flac", None, sound(&[codec::FLAC]), false));
    }
    if video.is_empty() || matches!(shape, Some(Shape::Speaker | Shape::Group)) {
        return result;
    }
    // Not Dolby: whether it plays is up to the television or amplifier behind the device, which nothing here is told, and
    // a load of it that does not play takes seconds to be refused.
    let aac = [codec::AAC];
    let mp4 = with_pictures(video, &[codec::H264, codec::HEVC, codec::AV1], &aac);
    let ts = with_pictures(video, &[codec::H264], &aac);
    let webm = with_pictures(
        video,
        &[codec::VP8, codec::VP9, codec::AV1],
        &[codec::OPUS, codec::VORBIS],
    );
    let hls = "application/vnd.apple.mpegurl";
    result.extend([
        format(known::MP4, None, mp4.clone(), false),
        format("video/webm", None, webm, false),
        format("application/dash+xml", Some(known::MP4), mp4.clone(), true),
        format(hls, Some(known::MPEG_TS), ts, true),
        format(hls, Some(known::MP4), mp4, true),
    ]);
    for image in [
        "image/jpeg",
        "image/png",
        "image/webp",
        "image/gif",
        "image/bmp",
        "image/apng",
    ] {
        let mut shown = format(image, None, Vec::new(), false);
        shown.limits = [
            (MAX_WIDTH, Value::from(1280_u64)),
            (MAX_HEIGHT, Value::from(720_u64)),
        ]
        .into_iter()
        .collect();
        result.push(shown);
    }
    result
}
