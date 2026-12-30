//! An item as the default media receiver is asked for it, and why it would not play one.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use cibucan::error;
use cibucan::guatiao::library::ProviderError;
use cibucan::receivers::{Failure, FailureCause, Media};
use cibucan_cast::message::{Image, MediaInformation, Metadata, Track};
use cibucan_media::facts;
use cibucan_media::formats::known;
use cibucan_media::outlets::essence;
use serde_json::Value;

/// The key of the item's `customData` that holds the host's name for it.
const ITEM: &str = "cibucanItemId";
/// The longest name kept, in bytes.
const ITEM_MOST: usize = 256;

/// The host's name for an item, as the device gives it back. A longer one than was ever sent is not ours.
pub(crate) fn item_id(custom_data: Option<&Value>) -> Option<String> {
    let id = custom_data?.get(ITEM)?.as_str()?;
    (!id.is_empty() && id.len() <= ITEM_MOST).then(|| id.to_string())
}

/// An item ready to be loaded.
pub(crate) struct Load {
    pub information: MediaInformation,
    pub autoplay: bool,
    /// Where to begin, in seconds.
    pub current_time: Option<f64>,
    /// How far behind the newest point to go once a live item says where that is.
    pub behind_ms: Option<u64>,
}

pub(crate) fn seconds(ms: u64) -> f64 {
    core::time::Duration::from_millis(ms).as_secs_f64()
}

fn tracks(media: &Media) -> Result<Option<Vec<Track>>, ProviderError> {
    if media.tracks.is_empty() {
        return Ok(None);
    }
    let tracks = media.tracks.iter().zip(1_i64..).map(|(track, id)| {
        if track.kind != facts::kind::TEXT {
            return Err(error::unsupported(
                "only text tracks can be given beside an item",
            ));
        }
        Ok(Track {
            track_id: id,
            kind: "TEXT".into(),
            subtype: Some("SUBTITLES".into()),
            track_content_id: Some(track.address.clone()),
            track_content_type: Some(essence(&track.format)),
            language: track.language.clone(),
            name: track.title.clone(),
        })
    });
    tracks.collect::<Result<_, _>>().map(Some)
}

/// What to send for `media`, at the wall-clock time `now_unix_ms`.
pub(crate) fn load(media: &Media, now_unix_ms: u64) -> Result<Load, ProviderError> {
    media.validate()?;
    if media.address.is_empty() || media.format.is_empty() {
        return Err(error::bad_value("an item needs an address and a format"));
    }
    if media.id.as_ref().is_some_and(|id| id.len() > ITEM_MOST) {
        return Err(error::bad_value("the item's id is over 256 bytes"));
    }
    let format = essence(&media.format);
    let picture = format.starts_with("image/");
    let stream_type = match (picture, media.live) {
        (true, _) => "NONE",
        (false, true) => "LIVE",
        (false, false) => "BUFFERED",
    };
    let has_words =
        media.title.is_some() || media.secondary_title.is_some() || !media.artwork.is_empty();
    let metadata = (has_words || picture).then(|| Metadata {
        metadata_type: if picture { 4 } else { 0 },
        title: media.title.clone(),
        subtitle: media.secondary_title.clone(),
        images: media
            .artwork
            .iter()
            .map(|url| Image { url: url.clone() })
            .collect(),
    });
    // A receiver takes a list's pieces for MPEG-TS unless it is told otherwise.
    let is_list = matches!(
        format.as_str(),
        "application/vnd.apple.mpegurl" | "application/x-mpegurl"
    );
    let piece = media.piece_format.as_deref().map(essence);
    let (segment, video_segment) = match piece.as_deref() {
        Some(known::MP4 | known::AUDIO_MP4) if is_list => (Some("fmp4"), Some("fmp4")),
        Some(known::MPEG_TS) if is_list => (Some("ts"), Some("mpeg2_ts")),
        _ => (None, None),
    };
    let start = media.range.as_ref().map_or(0, |range| range.start);
    let behind_ms = media
        .start_behind_ms
        .or_else(|| media.start_unix_ms.map(|at| now_unix_ms.saturating_sub(at)));
    let information = MediaInformation {
        content_id: media.address.clone(),
        content_url: Some(media.address.clone()),
        content_type: format,
        stream_type: stream_type.into(),
        duration: media.length_ms.filter(|_| !media.live).map(seconds),
        metadata,
        tracks: tracks(media)?,
        hls_segment_format: segment.map(ToString::to_string),
        hls_video_segment_format: video_segment.map(String::from),
        custom_data: media.id.as_ref().map(|id| serde_json::json!({ ITEM: id })),
    };
    Ok(Load {
        information,
        autoplay: !media.paused,
        current_time: (start > 0).then(|| seconds(start)),
        behind_ms,
    })
}

/// The cause where nothing says one.
pub(crate) fn unknown() -> FailureCause {
    FailureCause::Other("other".into())
}

/// Why an item did not play, from the receiver's `detailedErrorCode`. A load refused with no code is taken as the
/// format: the receiver says no more, and a host then tries the next one.
pub(crate) fn failure(code: Option<u32>, refused_load: bool, format: Option<&str>) -> Failure {
    let (why, reason) = match code {
        Some(103 | 301 | 311..=314 | 321 | 331) => (
            FailureCause::NotReached,
            "the device could not fetch the item",
        ),
        Some(102 | 104 | 110 | 315 | 316 | 322 | 332 | 400..=499) => {
            (FailureCause::Format, "the device could not read the item")
        }
        Some(200..=299) => (FailureCause::Refused, "the device refused a protected item"),
        None if refused_load => (FailureCause::Format, "the device did not load the item"),
        _ => (unknown(), "the item did not play"),
    };
    Failure {
        why,
        reason: reason.into(),
        format: format.map(ToString::to_string),
    }
}

/// The error a call answers with for a failure.
pub(crate) fn refusal(failure: &Failure) -> ProviderError {
    match failure.why {
        FailureCause::Format => error::unsupported(&failure.reason),
        FailureCause::NotReached => error::not_found(&failure.reason),
        _ => error::internal(&failure.reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cibucan::model::{Range, axis};
    use cibucan::receivers::MediaTrack;

    #[test]
    fn an_item_is_asked_for_as_its_kind_is() {
        let media = Media {
            address: "https://203.0.113.5/i/list.m3u8?ticket=abc".into(),
            format: "application/vnd.apple.mpegurl; charset=utf-8".into(),
            piece_format: Some("video/mp4".into()),
            title: Some("A title".into()),
            range: Some(Range {
                axis: axis::TIME.into(),
                start: 90_500,
                end: None,
            }),
            length_ms: Some(200_000),
            tracks: alloc::vec![MediaTrack {
                address: "https://203.0.113.5/i/en.vtt".into(),
                kind: "text".into(),
                format: "text/vtt".into(),
                language: Some("en".into()),
                title: None,
            }],
            ..Media::default()
        };
        let load = load(&media, 0).expect("an item");
        assert_eq!(load.current_time, Some(90.5));
        assert_eq!(load.behind_ms, None);
        let information = load.information;
        assert_eq!(information.content_type, "application/vnd.apple.mpegurl");
        assert_eq!(information.stream_type, "BUFFERED");
        assert_eq!(information.duration, Some(200.0));
        assert_eq!(information.hls_segment_format.as_deref(), Some("fmp4"));
        assert_eq!(information.tracks.as_ref().map(Vec::len), Some(1));
    }

    #[test]
    fn a_live_start_is_a_distance_behind_the_newest_point() {
        let mut media = Media {
            address: "https://203.0.113.5/live.mpd".into(),
            format: "application/dash+xml".into(),
            live: true,
            start_unix_ms: Some(10_000),
            ..Media::default()
        };
        let by_time = load(&media, 25_000).expect("an item");
        assert_eq!(by_time.behind_ms, Some(15_000));
        assert_eq!(by_time.current_time, None);
        assert_eq!(by_time.information.stream_type, "LIVE");
        media.start_unix_ms = None;
        media.start_behind_ms = Some(4_000);
        assert_eq!(load(&media, 0).expect("an item").behind_ms, Some(4_000));
    }

    #[test]
    fn only_text_is_given_beside_and_only_a_format_says_try_another() {
        let media = Media {
            address: "https://203.0.113.5/a.mp4".into(),
            format: "video/mp4".into(),
            tracks: alloc::vec![MediaTrack {
                kind: "sound".into(),
                ..MediaTrack::default()
            }],
            ..Media::default()
        };
        assert!(load(&media, 0).is_err());
        let why = |code, refused| failure(code, refused, None).why;
        assert_eq!(why(Some(104), true), FailureCause::Format);
        assert_eq!(why(Some(311), true), FailureCause::NotReached);
        assert_eq!(why(None, true), FailureCause::Format);
        assert_eq!(why(None, false), unknown());
        assert_eq!(why(Some(905), true), unknown());
    }
}
