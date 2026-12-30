//! What the device says, kept, and what a host is told of it.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use cibucan::model::{Range, axis};
use cibucan::receivers::{Action, Failure, Phase, Playing, RemoteState, RemoteTrack};
use cibucan_cast::message::{Application, MediaInformation, MediaStatus, Volume};
use cibucan_media::facts;
use cibucan_media::formats::medium;

use crate::load::{failure, item_id};

const PAUSE: u64 = 1;
const SEEK: u64 = 2;
const EDIT_TRACKS: u64 = 4096;

/// What this session loaded.
#[derive(Clone)]
pub(crate) struct Loaded {
    pub content_id: String,
    pub format: String,
    pub title: Option<String>,
    pub live: bool,
    /// The host's name for it.
    pub id: Option<String>,
    /// The media session the device gave it.
    pub session: Option<i64>,
}

/// One media session on the device.
#[derive(Default)]
pub(crate) struct Playback {
    pub id: i64,
    player: String,
    idle: Option<String>,
    fetching: bool,
    /// The place and when it was said, in milliseconds.
    pub at: Option<(u64, u64)>,
    /// Whether it last played or paused, buffering aside.
    playing: Option<bool>,
    speed: Option<u32>,
    commands: u64,
    pub active: Vec<i64>,
    info: Option<MediaInformation>,
    /// What can be gone to of a live item, in milliseconds.
    pub live_range: Option<(u64, u64)>,
    live_moves: Option<bool>,
}

#[derive(Default)]
pub(crate) struct Observed {
    pub volume: Option<Volume>,
    /// The application that runs, the idle screen aside.
    pub app: Option<Application>,
    pub session: Option<Playback>,
    /// The newest media session this run of the application spoke of; each load is given a higher number.
    pub newest: Option<i64>,
    /// The newest one when the item was loaded: what is said of it since is of the item before.
    pub replaced: Option<i64>,
    pub loaded: Option<Loaded>,
    /// A load was sent and nothing says yet how it went.
    pub loading: bool,
    pub failed: Option<Failure>,
    /// The last change seen was another controller's.
    pub changed_by_others: bool,
    /// A load or command of ours waits for its answer.
    pub commanding: bool,
}

/// Milliseconds of a time in seconds, where it is one.
fn ms(seconds: f64) -> Option<u64> {
    let duration = core::time::Duration::try_from_secs_f64(seconds).ok()?;
    u64::try_from(duration.as_millis()).ok()
}

/// A level or a speed in thousandths.
fn thousandths(value: f64, most: u32) -> Option<u32> {
    ms(value)
        .and_then(|value| u32::try_from(value).ok())
        .map(|value| value.min(most))
}

impl Observed {
    /// The receiver's volume, and whether another controller changed it.
    pub(crate) fn level(&mut self, volume: Option<Volume>, others: bool) {
        if let Some(volume) = volume {
            if others && self.volume.as_ref().is_some_and(|had| had != &volume) {
                self.changed_by_others = true;
            }
            self.volume = Some(volume);
        }
    }

    /// A media status. `theirs` when it answers another controller's request, `ours` when it answers a request of
    /// ours that changes something; neither for one said unasked or in answer to a look.
    pub(crate) fn media(
        &mut self,
        statuses: Vec<MediaStatus>,
        theirs: bool,
        ours: bool,
        now_unix_ms: u64,
    ) {
        let Some(status) = statuses.into_iter().next() else {
            self.session = None;
            return;
        };
        let id = status.media_session_id;
        self.newest = self.newest.max(Some(id));
        if self.session.as_ref().is_none_or(|session| session.id != id) {
            self.session = Some(Playback {
                id,
                ..Playback::default()
            });
        }
        let Some(session) = self.session.as_mut() else {
            return;
        };
        session.player = status.player_state;
        // Nobody pauses or resumes a device but somebody; it buffers by itself. A change made by a request of
        // ours is announced before the answer to it.
        let playing = match session.player.as_str() {
            "PLAYING" => Some(true),
            "PAUSED" => Some(false),
            _ => None,
        };
        let toggled = playing
            .zip(session.playing)
            .is_some_and(|(now, was)| now != was);
        // What a request of ours set going is not compared with what came before it.
        session.playing = playing.or(session.playing.filter(|_| !ours));
        if theirs || (!ours && !self.commanding && toggled) {
            self.changed_by_others = true;
        } else if ours {
            self.changed_by_others = false;
        }
        session.idle = status.idle_reason;
        if let Some(at) = status.current_time.and_then(ms) {
            session.at = Some((at, now_unix_ms));
        }
        if let Some(rate) = status
            .playback_rate
            .and_then(|rate| thousandths(rate, 16_000))
        {
            session.speed = Some(rate);
        }
        if let Some(commands) = status.supported_media_commands {
            session.commands = commands;
        }
        if let Some(active) = status.active_track_ids {
            session.active = active;
        }
        if let Some(range) = status.live_seekable_range
            && let (Some(start), Some(end)) = (ms(range.start), ms(range.end))
        {
            session.live_range = Some((start, end));
            session.live_moves = range.is_moving_window.or(session.live_moves);
        }
        session.fetching = false;
        let mut info = status.media;
        if let Some(extended) = status.extended_status {
            session.fetching = extended.player_state == "LOADING";
            info = info.or(extended.media);
        }
        if let Some(mut info) = info {
            // A later status of the same item may say less of it.
            if let Some(had) = &session.info
                && (info.content_id.is_empty() || had.content_id == info.content_id)
            {
                if info.content_id.is_empty() {
                    info.content_id.clone_from(&had.content_id);
                }
                if info.content_type.is_empty() {
                    info.content_type.clone_from(&had.content_type);
                    info.stream_type.clone_from(&had.stream_type);
                }
                info.duration = info.duration.or(had.duration);
                info.custom_data = info.custom_data.or_else(|| had.custom_data.clone());
                info.metadata = info.metadata.or_else(|| had.metadata.clone());
                info.tracks = info.tracks.or_else(|| had.tracks.clone());
            }
            session.info = Some(info);
        }
        match (session.player.as_str(), session.idle.as_deref()) {
            ("PLAYING" | "PAUSED" | "BUFFERING", _) => self.failed = None,
            ("IDLE", Some("ERROR")) if self.failed.is_none() && Some(id) > self.replaced => {
                let format = session.info.as_ref().map(|info| info.content_type.as_str());
                self.failed = Some(failure(None, false, format));
            }
            _ => {}
        }
    }

    /// Whether there is an item whose place moves or may begin to.
    pub(crate) fn item_on(&self) -> bool {
        let session = self.session.as_ref();
        self.loading || session.is_some_and(|s| s.fetching || s.player != "IDLE")
    }

    /// Whether what plays was loaded by somebody else.
    fn item_is_theirs(&self) -> bool {
        let playing = self.session.as_ref().and_then(|s| s.info.as_ref());
        let ours = self.loaded.as_ref();
        match playing {
            Some(info) => ours.is_none_or(|ours| ours.content_id != info.content_id),
            None => false,
        }
    }

    /// The host's name for what plays: known of what this session loaded while it is that, and else what the
    /// device gives back.
    fn name(&self, session: &Playback, info: &MediaInformation) -> Option<String> {
        let said = item_id(info.custom_data.as_ref());
        let Some(loaded) = &self.loaded else {
            return said;
        };
        let tied = loaded.session == Some(session.id);
        let same = loaded.content_id == info.content_id;
        loaded
            .id
            .clone()
            .filter(|id| same && (tied || said.as_ref() == Some(id)))
    }

    fn phase(&self) -> Phase {
        if self.loading {
            return Phase::Loading;
        }
        // A status of something playing clears a failure, so one that is still here holds.
        if self.failed.is_some() {
            return Phase::Failed;
        }
        let Some(session) = &self.session else {
            return Phase::Idle;
        };
        match session.player.as_str() {
            // Said while the buffer still fills: nothing moves.
            "PLAYING" if session.speed == Some(0) => Phase::Waiting,
            "PLAYING" => Phase::Playing,
            "PAUSED" => Phase::Paused,
            "BUFFERING" => Phase::Waiting,
            "LOADING" => Phase::Loading,
            "IDLE" if session.fetching => Phase::Loading,
            "IDLE" if session.idle.as_deref() == Some("FINISHED") => Phase::Ended,
            "IDLE" => Phase::Idle,
            _ => Phase::Other("other".into()),
        }
    }

    /// What is playing, from the device's words or from what was just asked of it. No address is kept.
    fn playing(&self, phase: &Phase) -> Option<Playing> {
        if *phase == Phase::Idle {
            return None;
        }
        let asked = self.loaded.as_ref().map(|loaded| Playing {
            id: loaded.id.clone(),
            title: loaded.title.clone(),
            format: Some(loaded.format.clone()),
            live: loaded.live,
        });
        if self.loading || self.failed.is_some() {
            return asked;
        }
        let session = self.session.as_ref()?;
        let info = session.info.as_ref().map(|info| Playing {
            id: self.name(session, info),
            title: info.metadata.as_ref().and_then(|m| m.title.clone()),
            format: (!info.content_type.is_empty()).then(|| info.content_type.clone()),
            live: info.stream_type == "LIVE",
        });
        info.or_else(|| {
            let tied = self
                .loaded
                .as_ref()
                .is_some_and(|l| l.session == Some(session.id));
            asked.map(|mut asked| {
                asked.id = asked.id.filter(|_| tied);
                asked
            })
        })
    }

    fn tracks(&self) -> Vec<RemoteTrack> {
        let Some(session) = &self.session else {
            return Vec::new();
        };
        let tracks = session.info.as_ref().and_then(|info| info.tracks.as_ref());
        tracks
            .into_iter()
            .flatten()
            .take(64)
            .map(|track| RemoteTrack {
                id: track.track_id.to_string(),
                kind: match track.kind.as_str() {
                    "TEXT" => facts::kind::TEXT,
                    "AUDIO" => medium::SOUND,
                    _ => medium::PICTURE,
                }
                .into(),
                language: track.language.clone(),
                title: track.name.clone(),
                chosen: session.active.contains(&track.track_id),
            })
            .collect()
    }

    pub(crate) fn state(&self) -> RemoteState {
        let phase = self.phase();
        let playing = self.playing(&phase);
        let live = playing.as_ref().is_some_and(|playing| playing.live);
        let active = matches!(phase, Phase::Playing | Phase::Paused | Phase::Waiting);
        let session = self
            .session
            .as_ref()
            .filter(|_| !self.loading && self.failed.is_none());
        let picture = playing
            .as_ref()
            .and_then(|playing| playing.format.as_deref())
            .is_some_and(|format| format.starts_with("image/"));
        let at = session
            .filter(|_| (active || phase == Phase::Ended) && !picture)
            .and_then(|session| session.at);
        let range = session.filter(|_| live).and_then(|s| s.live_range);
        let length_ms = session
            .filter(|_| !live)
            .and_then(|s| s.info.as_ref())
            .and_then(|info| info.duration)
            .and_then(ms)
            .filter(|length| *length > 0);
        let tracks = if active { self.tracks() } else { Vec::new() };

        let mut can = Vec::new();
        let volume = self.volume.as_ref();
        if volume.is_some_and(|v| v.control_type.as_deref() != Some("fixed")) {
            can.extend([Action::Volume, Action::Mute]);
        }
        if let Some(session) = session.filter(|_| active) {
            if session.commands & PAUSE != 0 {
                can.extend([Action::Play, Action::Pause]);
            }
            if session.commands & SEEK != 0 && (!live || range.is_some()) {
                can.push(Action::Seek);
                if live {
                    can.push(Action::LiveEdge);
                }
            }
            if session.commands & EDIT_TRACKS != 0 && !tracks.is_empty() {
                can.push(Action::Track);
            }
            can.push(Action::Stop);
        }

        let failed = self.failed.clone().filter(|_| phase == Phase::Failed);
        let by_others = phase != Phase::Idle && (self.changed_by_others || self.item_is_theirs());
        RemoteState {
            phase,
            at_ms: at.map(|(at, _)| at),
            at_unix_ms: at.map(|(_, when)| when),
            length_ms,
            live_range: range.map(|(start, end)| Range {
                axis: axis::TIME.into(),
                start,
                end: Some(end),
            }),
            live_moves: range.and(session.and_then(|s| s.live_moves)),
            behind_ms: range
                .zip(at)
                .map(|((_, end), (at, _))| end.saturating_sub(at)),
            // The device does not say what time of day a point of a stream is.
            shown_unix_ms: None,
            speed: session.and_then(|s| s.speed).filter(|_| active),
            volume: volume
                .and_then(|v| v.level)
                .and_then(|level| thousandths(level, 1000)),
            muted: volume.and_then(|v| v.muted),
            media: playing,
            by_others,
            can,
            failed,
            tracks,
        }
    }
}

/// The state without what moves as time does: two that differ only there are not told of twice.
pub(crate) fn without_place(state: &RemoteState) -> RemoteState {
    let mut state = state.clone();
    state.at_ms = state.at_ms.map(|_| 0);
    state.at_unix_ms = None;
    state.behind_ms = state.behind_ms.map(|_| 0);
    if let Some(range) = state.live_range.as_mut() {
        range.start = 0;
        range.end = range.end.map(|_| 0);
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(text: &str) -> Vec<MediaStatus> {
        serde_json::from_str(text).expect("a status")
    }

    #[test]
    fn a_status_that_says_little_keeps_what_was_said() {
        let mut observed = Observed::default();
        observed.media(
            status(
                r#"[{"mediaSessionId":1,"playerState":"PLAYING","currentTime":2.5,"supportedMediaCommands":3,
                    "media":{"contentId":"c","contentType":"video/mp4","streamType":"BUFFERED","duration":60,
                             "metadata":{"title":"T"}}}]"#,
            ),
            false,
            true,
            1_000,
        );
        observed.media(
            status(r#"[{"mediaSessionId":1,"playerState":"PAUSED","currentTime":3}]"#),
            false,
            false,
            2_000,
        );
        let state = observed.state();
        assert_eq!(state.phase, Phase::Paused);
        assert_eq!((state.at_ms, state.at_unix_ms), (Some(3_000), Some(2_000)));
        assert_eq!(state.length_ms, Some(60_000));
        assert_eq!(state.media.and_then(|m| m.title).as_deref(), Some("T"));
        assert!(state.by_others);
        assert!(state.can.contains(&Action::Seek) && state.can.contains(&Action::Stop));
        assert!(!state.can.contains(&Action::Volume));
    }

    #[test]
    fn what_our_own_request_set_going_is_not_anothers() {
        let mut observed = Observed::default();
        let mut said = |player: &str, ours| {
            let text = format!(r#"[{{"mediaSessionId":1,"playerState":"{player}"}}]"#);
            observed.media(status(&text), false, ours, 0);
            observed.changed_by_others
        };
        assert!(!said("PAUSED", true));
        // Our PLAY is answered as buffering, and the device says later that it plays.
        assert!(!said("BUFFERING", true));
        assert!(!said("PLAYING", false));
        // It buffers by itself, and somebody then pauses it.
        assert!(!said("BUFFERING", false));
        assert!(said("PAUSED", false));
    }

    #[test]
    fn a_live_item_says_how_far_behind_it_is() {
        let mut observed = Observed::default();
        observed.media(
            status(
                r#"[{"mediaSessionId":1,"playerState":"BUFFERING","currentTime":90,"supportedMediaCommands":2,
                    "liveSeekableRange":{"start":30,"end":100},
                    "media":{"contentId":"c","contentType":"application/dash+xml","streamType":"LIVE",
                             "duration":-1}}]"#,
            ),
            false,
            true,
            0,
        );
        let state = observed.state();
        assert_eq!(state.phase, Phase::Waiting);
        assert_eq!(state.behind_ms, Some(10_000));
        assert_eq!(state.length_ms, None);
        assert!(state.can.contains(&Action::LiveEdge));
        let range = state.live_range.expect("a range");
        assert_eq!((range.start, range.end), (30_000, Some(100_000)));
    }
}
