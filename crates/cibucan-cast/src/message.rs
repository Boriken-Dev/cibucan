//! The JSON bodies of the receiver, media and discovery namespaces.
//!
//! Sent bodies are [`Request`]s; received ones are read by [`Reply::read`], which passes over what it does not know.
//! A media body holds the address the device fetches, so none of these show their content in `Debug`.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The application id of the default media receiver.
pub const DEFAULT_MEDIA_RECEIVER: &str = "CC1AD845";

macro_rules! opaque {
    ($($name:ident),*) => {$(
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct(stringify!($name)).finish_non_exhaustive()
            }
        }
    )*};
}

/// A body to send. [`Request::body`] numbers it.
#[derive(Serialize)]
#[serde(
    tag = "type",
    rename_all = "SCREAMING_SNAKE_CASE",
    rename_all_fields = "camelCase"
)]
#[non_exhaustive]
// A request lives only until it is sent.
#[allow(clippy::large_enum_variant)]
pub enum Request {
    /// Open a virtual connection to an endpoint.
    Connect,
    /// Close a virtual connection.
    Close,
    /// Are you there?
    Ping,
    /// The answer to a ping.
    Pong,
    /// Ask a receiver or a media session what it is doing.
    GetStatus,
    /// Ask a device who it is, on the discovery namespace.
    GetDeviceInfo,
    /// Start an application, on the receiver namespace.
    Launch {
        /// Which application.
        app_id: String,
    },
    /// Set the device's level or mute, on the receiver namespace.
    SetVolume {
        /// What to change.
        volume: Volume,
    },
    /// End an application (receiver namespace, `session_id`) or a media session (media namespace).
    Stop {
        /// The application's session.
        #[serde(skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        /// The media session.
        #[serde(skip_serializing_if = "Option::is_none")]
        media_session_id: Option<i64>,
    },
    /// Fetch and play an item.
    Load {
        /// The item.
        media: MediaInformation,
        /// Whether to begin playing.
        autoplay: bool,
        /// Where to begin, in seconds on the item's own clock.
        #[serde(skip_serializing_if = "Option::is_none")]
        current_time: Option<f64>,
    },
    /// Resume.
    Play {
        /// The media session.
        media_session_id: i64,
    },
    /// Pause.
    Pause {
        /// The media session.
        media_session_id: i64,
    },
    /// Go to a time.
    Seek {
        /// The media session.
        media_session_id: i64,
        /// In seconds on the item's own clock.
        current_time: f64,
    },
    /// Choose which tracks play.
    EditTracksInfo {
        /// The media session.
        media_session_id: i64,
        /// Every track that is to be active.
        active_track_ids: Vec<i64>,
    },
}

opaque!(Request);

impl Request {
    /// The body as it is sent, with its `requestId` when it asks for an answer.
    ///
    /// # Panics
    ///
    /// Never for these types: each serializes to a JSON object.
    pub fn body(&self, request_id: Option<u32>) -> Value {
        let mut body = serde_json::to_value(self).expect("a request is a JSON object");
        if let Some(id) = request_id {
            body["requestId"] = id.into();
        }
        body
    }
}

/// A device's level and mute.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Volume {
    /// From 0 to 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<f64>,
    /// Whether it is muted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub muted: Option<bool>,
    /// `attenuation`, `master` or `fixed`: the last cannot be changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_type: Option<String>,
}

/// An application running on a receiver.
#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Application {
    /// The application.
    pub app_id: String,
    /// Its run, by which it is stopped.
    pub session_id: String,
    /// The endpoint that takes its messages.
    pub transport_id: String,
    /// What to call it.
    pub display_name: Option<String>,
    /// What it says it is doing.
    pub status_text: Option<String>,
    /// Whether it is the screen shown when nothing runs.
    pub is_idle_screen: bool,
    /// What it speaks.
    pub namespaces: Vec<Namespace>,
}

opaque!(Application);

/// One namespace an application speaks.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Namespace {
    /// The namespace.
    pub name: String,
}

/// What a receiver is doing.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ReceiverStatus {
    /// The applications running; none when the device is idle.
    pub applications: Vec<Application>,
    /// The device's level.
    pub volume: Option<Volume>,
}

/// An item, as it is loaded and as a media status says it.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MediaInformation {
    /// The item's name to the receiver: here its address.
    pub content_id: String,
    /// The address fetched, where it is not `content_id`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_url: Option<String>,
    /// Its media type.
    pub content_type: String,
    /// `BUFFERED`, `LIVE` or `NONE`.
    pub stream_type: String,
    /// In seconds; absent or negative when not known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    /// What to show.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    /// The tracks given beside it, or found in it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tracks: Option<Vec<Track>>,
    /// The kind of an HLS list's pieces: `ts`, `fmp4` and others.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hls_segment_format: Option<String>,
    /// The kind of an HLS list's pictures: `mpeg2_ts` or `fmp4`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hls_video_segment_format: Option<String>,
    /// What the sender attached to the item, which the receiver gives back.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_data: Option<Value>,
}

opaque!(MediaInformation);

/// What to show of an item.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Metadata {
    /// 0 is general, 4 a photograph.
    pub metadata_type: u32,
    /// The title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// A second line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// Artwork.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<Image>,
}

opaque!(Metadata);

/// A picture's address.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Image {
    /// Where it is.
    pub url: String,
}

opaque!(Image);

/// One track of an item.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Track {
    /// Unique in its item.
    pub track_id: i64,
    /// `TEXT`, `AUDIO` or `VIDEO`.
    #[serde(rename = "type")]
    pub kind: String,
    /// For text: `SUBTITLES`, `CAPTIONS` and others.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
    /// The address of a track given beside the item.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_content_id: Option<String>,
    /// Its media type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_content_type: Option<String>,
    /// Its language.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// What to show.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

opaque!(Track);

/// The part of a live item that can be gone to, in seconds.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SeekableRange {
    /// Where it begins.
    pub start: f64,
    /// Where it ends.
    pub end: f64,
    /// Whether the beginning moves on with the end.
    pub is_moving_window: Option<bool>,
}

/// What a media session says beside its state.
#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ExtendedStatus {
    /// `LOADING` while an item is fetched.
    pub player_state: String,
    /// The item being fetched.
    pub media: Option<MediaInformation>,
}

opaque!(ExtendedStatus);

/// A media session's state. A status that changes little leaves most of it out.
#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MediaStatus {
    /// The session.
    pub media_session_id: i64,
    /// `IDLE`, `PLAYING`, `PAUSED` or `BUFFERING`.
    pub player_state: String,
    /// Why it is idle: `FINISHED`, `CANCELLED`, `INTERRUPTED` or `ERROR`.
    pub idle_reason: Option<String>,
    /// In seconds on the item's own clock.
    pub current_time: Option<f64>,
    /// 1 is as made.
    pub playback_rate: Option<f64>,
    /// The commands it takes, by bit.
    pub supported_media_commands: Option<u64>,
    /// The tracks that play.
    pub active_track_ids: Option<Vec<i64>>,
    /// The item, when it changed or was asked for.
    pub media: Option<MediaInformation>,
    /// What can be gone to of a live item.
    pub live_seekable_range: Option<SeekableRange>,
    /// What it says beside its state.
    pub extended_status: Option<ExtendedStatus>,
}

opaque!(MediaStatus);

/// Who a device says it is.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DeviceInfo {
    /// Its id.
    pub device_id: String,
    /// The name its owner gave it.
    pub friendly_name: String,
    /// Its model.
    pub device_model: String,
    /// What it can do, by bit.
    #[serde(alias = "deviceCapabilities")]
    pub capabilities: u64,
}

/// A body received.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Reply {
    /// A ping to answer.
    Ping,
    /// The answer to a ping.
    Pong,
    /// The virtual connection from the sender of this message is over.
    Close,
    /// What the receiver is doing.
    ReceiverStatus(ReceiverStatus),
    /// What the media sessions are doing.
    MediaStatus(Vec<MediaStatus>),
    /// A load did not come to anything: `LOAD_FAILED`, with its error code where it says one.
    LoadFailed(Option<u32>),
    /// Another load took the place of this one.
    LoadCancelled,
    /// An application did not start.
    LaunchError,
    /// A request the receiver cannot take.
    Invalid,
    /// A playback error, with its code where it says one.
    Error(Option<u32>),
    /// Who the device is.
    DeviceInfo(DeviceInfo),
}

impl Reply {
    /// The reply in a body and the `requestId` it answers, `0` for one nobody asked for. `None` for a body of a type
    /// not known here or not of its type's shape.
    pub fn read(body: &Value) -> Option<(u32, Reply)> {
        fn model<T: for<'de> Deserialize<'de>>(value: &Value) -> Option<T> {
            T::deserialize(value).ok()
        }
        // The receiver and discovery namespaces name the type in `responseType` in some answers.
        let kind = body["type"]
            .as_str()
            .or_else(|| body["responseType"].as_str())?;
        let id = body["requestId"]
            .as_u64()
            .and_then(|id| u32::try_from(id).ok())
            .unwrap_or(0);
        let code = || {
            body["detailedErrorCode"]
                .as_u64()
                .and_then(|code| u32::try_from(code).ok())
        };
        let reply = match kind {
            "PING" => Reply::Ping,
            "PONG" => Reply::Pong,
            "CLOSE" => Reply::Close,
            "RECEIVER_STATUS" => Reply::ReceiverStatus(model(&body["status"])?),
            "MEDIA_STATUS" => Reply::MediaStatus(model(&body["status"])?),
            "LOAD_FAILED" => Reply::LoadFailed(code()),
            "LOAD_CANCELLED" => Reply::LoadCancelled,
            "LAUNCH_ERROR" => Reply::LaunchError,
            "INVALID_REQUEST" | "INVALID_PLAYER_STATE" => Reply::Invalid,
            "ERROR" => Reply::Error(code()),
            "GET_DEVICE_INFO" | "DEVICE_INFO" => Reply::DeviceInfo(model(body)?),
            _ => return None,
        };
        Some((id, reply))
    }
}
