//! The provider against a scripted device on loopback.

mod scripted;

extern crate alloc;

use alloc::sync::Arc;
use core::time::Duration;
use std::sync::mpsc;
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::Instant;

use cibucan::error;
use cibucan::guatiao::{Status, Value};
use cibucan::guatiao::library::{Object, ProviderError};
use cibucan::receivers::{
    Action, Command, FailureCause, Found, FoundEvents, Media, MediaTrack, Phase, Receivers, Remote,
    RemoteEvents, RemoteState, Shape,
};
use cibucan_chromecast::{Chromecast, Record};

use scripted::Scripted;

const ID: &str = "0123456789abcdef0123456789abcdef";

enum Event {
    Changed(RemoteState),
    Away,
    Back(RemoteState),
    Gone,
}

struct Events(mpsc::Sender<Event>);

impl RemoteEvents for Events {
    fn changed(&mut self, state: RemoteState) -> Result<(), ProviderError> {
        let _ = self.0.send(Event::Changed(state));
        Ok(())
    }
    fn away(&mut self, _: &str) {
        let _ = self.0.send(Event::Away);
    }
    fn back(&mut self, state: RemoteState) -> Result<(), ProviderError> {
        let _ = self.0.send(Event::Back(state));
        Ok(())
    }
    fn gone(&mut self, _: &str) {
        let _ = self.0.send(Event::Gone);
    }
}

/// The first event `wanted` picks, others passed over.
fn event<T>(events: &mpsc::Receiver<Event>, mut wanted: impl FnMut(Event) -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let left = until.saturating_duration_since(Instant::now());
        let event = events.recv_timeout(left).expect("the event");
        if let Some(found) = wanted(event) {
            return found;
        }
    }
}

fn changed(events: &mpsc::Receiver<Event>, wanted: impl Fn(&RemoteState) -> bool) -> RemoteState {
    event(events, |event| match event {
        Event::Changed(state) if wanted(&state) => Some(state),
        _ => None,
    })
}

fn provider() -> Chromecast {
    Chromecast::builder()
        .search(false)
        .answer_timeout(Duration::from_secs(2))
        .ping_every(Duration::from_millis(100))
        .silence_limit(Duration::from_millis(600))
        .give_up_after(Duration::from_secs(20))
        .build()
}

fn added(provider: &Chromecast, device: &Scripted) {
    let receiver = provider.add(&device.address.to_string()).expect("added");
    assert_eq!(receiver.id, ID);
}

fn open(provider: &Chromecast) -> (Object<dyn Remote>, mpsc::Receiver<Event>) {
    let (send, events) = mpsc::channel();
    let remote = provider
        .open(ID, Events(send).into_object())
        .expect("opened");
    (remote, events)
}

fn movie() -> Media {
    Media {
        address: "https://203.0.113.7/item.mp4?ticket=secret".into(),
        format: "video/mp4".into(),
        title: Some("A film".into()),
        length_ms: Some(600_000),
        ..Media::default()
    }
}

#[test]
fn a_device_at_a_typed_address_says_who_it_is() {
    let device = Scripted::start();
    let provider = provider();
    let receiver = provider.add(&device.address.to_string()).expect("added");
    assert_eq!(receiver.id, ID);
    assert_eq!(receiver.name, "Living room");
    assert_eq!(receiver.shape, Some(Shape::Screen));
    assert_eq!(receiver.addresses, [device.address.to_string()]);
    assert!(receiver.takes.iter().all(|takes| takes.not_sure));
    assert!(receiver.takes.iter().any(|t| t.format == "video/mp4"));
    let mut tracks = receiver.takes.iter().flat_map(|takes| &takes.tracks);
    assert!(!tracks.any(|track| ["ac3", "eac3"].contains(&track.encoding.as_str())));
    for takes in &receiver.takes {
        for track in takes.tracks.iter().filter(|track| track.encoding == "aac") {
            let most = track.limits.get("max_channels");
            assert_eq!(most, Some(&Value::from(2_u64)), "{}", takes.format);
        }
    }
    assert_eq!(provider.found().expect("found").receivers, [receiver]);
    assert!(provider.add("http://203.0.113.7/").is_err());
}

#[test]
fn the_contract_every_receiver_keeps() {
    let device = Scripted::start();
    let provider = provider();
    added(&provider, &device);
    cibucan::testing::receivers::suite(&provider, ID, movie(), || {
        thread::sleep(Duration::from_millis(100));
    });
}

#[test]
fn opening_stops_and_starts_nothing_and_commands_reach_the_device() {
    let device = Scripted::start();
    let provider = provider();
    added(&provider, &device);
    let (mut remote, events) = open(&provider);
    let idle = remote.state().expect("state");
    assert_eq!(idle.phase, Phase::Idle);
    assert_eq!(idle.volume, Some(500));
    assert_eq!(idle.can, [Action::Volume, Action::Mute]);
    assert!(device.requests("LAUNCH").is_empty() && device.requests("LOAD").is_empty());

    assert!(remote.command(Command::Pause).is_err());
    let mut media = movie();
    media.tracks = vec![MediaTrack {
        address: "https://203.0.113.7/en.vtt".into(),
        kind: "text".into(),
        format: "text/vtt".into(),
        language: Some("en".into()),
        title: Some("English".into()),
    }];
    remote.load(media).expect("loaded");
    let loading = changed(&events, |state| state.phase == Phase::Loading);
    assert_eq!(
        loading.media.and_then(|m| m.title).as_deref(),
        Some("A film")
    );
    let playing = remote.state().expect("state");
    assert_eq!(playing.phase, Phase::Playing);
    assert_eq!(playing.length_ms, Some(600_000));
    assert!(!playing.by_others);
    for action in [Action::Pause, Action::Seek, Action::Track, Action::Stop] {
        assert!(playing.can.contains(&action), "{action:?}");
    }
    assert!(!format!("{playing:?}").contains("secret"));
    let load = &device.requests("LOAD")[0];
    assert_eq!(load["media"]["streamType"], "BUFFERED");
    assert_eq!(load["media"]["tracks"][0]["trackContentType"], "text/vtt");

    remote.command(Command::Pause).expect("paused");
    assert_eq!(remote.state().expect("state").phase, Phase::Paused);
    remote.command(Command::Play).expect("resumed");
    remote
        .command(Command::Seek { ms: 90_500 })
        .expect("sought");
    assert_eq!(remote.state().expect("state").at_ms, Some(90_500));
    assert_eq!(device.requests("SEEK")[0]["currentTime"], 90.5);
    remote
        .command(Command::Volume { level: 250 })
        .expect("turned");
    remote
        .command(Command::Mute { muted: true })
        .expect("muted");
    let state = remote.state().expect("state");
    assert_eq!((state.volume, state.muted), (Some(250), Some(true)));
    assert!(remote.command(Command::Volume { level: 1001 }).is_err());

    let track = Command::Track {
        kind: "text".into(),
        id: Some("1".into()),
    };
    remote.command(track).expect("chosen");
    assert!(remote.state().expect("state").tracks[0].chosen);
    let none = Command::Track {
        kind: "text".into(),
        id: None,
    };
    remote.command(none).expect("off");
    assert!(!remote.state().expect("state").tracks[0].chosen);
    let missing = Command::Track {
        kind: "text".into(),
        id: Some("9".into()),
    };
    assert!(remote.command(missing).is_err());

    assert_eq!(
        remote.next(movie()).expect_err("no queue").status,
        Status::GUATIAO_ERR_UNSUPPORTED
    );
    remote.command(Command::Stop).expect("stopped");
    assert_eq!(remote.state().expect("state").phase, Phase::Idle);
    remote.leave(false).expect("left");
    assert!(remote.state().is_err());
}

#[test]
fn what_somebody_else_does_is_told() {
    let device = Scripted::start();
    let provider = provider();
    added(&provider, &device);
    let (mut remote, events) = open(&provider);
    remote.load(movie()).expect("loaded");

    device.another_sets("PAUSED", 12.0);
    let paused = changed(&events, |state| state.phase == Phase::Paused);
    assert!(paused.by_others);
    assert_eq!(paused.at_ms, Some(12_000));
    device.another_turns(0.9);
    let turned = changed(&events, |state| state.volume == Some(900));
    assert!(turned.by_others);
    remote.command(Command::Play).expect("resumed");
    assert!(!remote.state().expect("state").by_others);
    device.finish();
    let ended = changed(&events, |state| state.phase == Phase::Ended);
    assert!(!ended.can.contains(&Action::Pause));

    // A session that did not load the item sees it as another's.
    remote.load(movie()).expect("loaded");
    remote.leave(false).expect("left");
    let (mut again, _events) = open(&provider);
    let state = again.state().expect("state");
    assert_eq!(state.phase, Phase::Playing);
    assert!(state.by_others);
    assert_eq!(device.requests("LAUNCH").len(), 1);
    assert!(device.requests("STOP").is_empty());
}

#[test]
fn a_refused_format_says_to_try_another() {
    let device = Scripted::start();
    device.refuse("video/webm");
    let provider = provider();
    added(&provider, &device);
    let (mut remote, events) = open(&provider);
    let mut media = movie();
    media.format = "video/webm".into();
    let refused = remote.load(media).expect_err("refused");
    assert_eq!(refused.status, Status::GUATIAO_ERR_UNSUPPORTED);
    let failed = changed(&events, |state| state.phase == Phase::Failed);
    let failure = failed.failed.expect("a cause");
    assert_eq!(failure.why, FailureCause::Format);
    assert_eq!(failure.format.as_deref(), Some("video/webm"));
    assert!(!failure.reason.contains("secret"));
    remote.load(movie()).expect("another is taken");
    assert_eq!(remote.state().expect("state").phase, Phase::Playing);
}

#[test]
fn a_device_that_will_not_start_its_receiver_refuses() {
    let device = Scripted::start();
    device.refuse_launches(2);
    let provider = provider();
    added(&provider, &device);
    let (mut remote, _events) = open(&provider);
    assert!(remote.load(movie()).is_err());
    let failure = remote.state().expect("state").failed.expect("a cause");
    assert_eq!(failure.why, FailureCause::Refused);
    assert_eq!(device.requests("LAUNCH").len(), 2);
}

#[test]
fn a_receiver_that_will_not_start_is_asked_once_more() {
    let device = Scripted::start();
    device.refuse_launches(1);
    let provider = provider();
    added(&provider, &device);
    let (mut remote, _events) = open(&provider);
    remote.load(movie()).expect("the second launch");
    assert_eq!(remote.state().expect("state").phase, Phase::Playing);
    assert_eq!(device.requests("LAUNCH").len(), 2);
}

/// A provider whose load gives up soon enough for a test to see a load that is lost.
fn hurried(device: &Scripted) -> Chromecast {
    let provider = Chromecast::builder()
        .search(false)
        .load_timeout(Duration::from_secs(8))
        .build();
    added(&provider, device);
    provider
}

#[test]
fn a_load_with_no_word_at_all_is_sent_once_more() {
    let device = Scripted::start();
    device.lose_loads(1);
    let provider = hurried(&device);
    let (mut remote, _events) = open(&provider);
    remote.load(movie()).expect("the second load");
    assert_eq!(remote.state().expect("state").phase, Phase::Playing);
    assert_eq!(device.requests("LOAD").len(), 2);
}

#[test]
fn a_receiver_just_started_is_loaded_once_it_answers() {
    let device = Scripted::start();
    device.warm_up(Duration::from_millis(1500));
    let provider = hurried(&device);
    let (mut remote, _events) = open(&provider);
    remote.load(movie()).expect("loaded");
    assert_eq!(remote.state().expect("state").phase, Phase::Playing);
    assert_eq!(device.requests("LOAD").len(), 1);
}

#[test]
fn playing_at_no_speed_is_waiting() {
    let device = Scripted::start();
    let provider = provider();
    added(&provider, &device);
    let (mut remote, events) = open(&provider);
    remote.load(movie()).expect("loaded");
    device.says("PLAYING", 0.0);
    let still = changed(&events, |state| state.speed == Some(0));
    assert_eq!(still.phase, Phase::Waiting);
    device.says("PLAYING", 1.0);
    let moving = changed(&events, |state| state.speed == Some(1000));
    assert_eq!(moving.phase, Phase::Playing);
    device.says("PAUSED", 1.0);
    changed(&events, |state| state.phase == Phase::Paused);
}

#[test]
fn our_own_command_announced_before_its_answer_is_not_anothers() {
    let device = Scripted::start();
    device.announces_first();
    let provider = provider();
    added(&provider, &device);
    let (mut remote, events) = open(&provider);
    remote.load(movie()).expect("loaded");
    remote.command(Command::Pause).expect("paused");
    remote.command(Command::Play).expect("resumed");
    assert!(!remote.state().expect("state").by_others);
    let theirs = events
        .try_iter()
        .any(|event| matches!(event, Event::Changed(state) if state.by_others));
    assert!(!theirs);
}

/// Waits until the session's own state is as wanted.
fn comes(remote: &mut Object<dyn Remote>, wanted: impl Fn(&RemoteState) -> bool) -> RemoteState {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let state = remote.state().expect("state");
        if wanted(&state) {
            return state;
        }
        assert!(Instant::now() < until, "{state:?}");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn the_place_is_asked_for_while_an_item_is_on() {
    let device = Scripted::start();
    let provider = provider();
    added(&provider, &device);
    let (mut remote, events) = open(&provider);
    remote.load(movie()).expect("loaded");
    for command in [Command::Pause, Command::Play, Command::Seek { ms: 1_000 }] {
        let asked = device.asked_of_media("GET_STATUS");
        remote.command(command).expect("done");
        let until = Instant::now() + Duration::from_secs(2);
        while device.asked_of_media("GET_STATUS") == asked {
            assert!(Instant::now() < until, "not asked after a command");
            thread::sleep(Duration::from_millis(20));
        }
    }
    device.another_sets("PAUSED", 2.0);
    changed(&events, |state| state.phase == Phase::Paused);
    device.moves_quietly(77.0);
    let state = comes(&mut remote, |state| state.at_ms == Some(77_000));
    // Looking is no command: what another did stays another's.
    assert!(state.by_others);
    let told = events
        .try_iter()
        .any(|event| matches!(event, Event::Changed(state) if state.at_ms == Some(77_000)));
    assert!(!told, "a change of the place alone is not told");
}

#[test]
fn a_start_behind_that_the_device_undoes_is_sought_again() {
    let device = Scripted::start();
    device.live_range(10.0, 100.0, true);
    device.jumps_after_a_seek();
    let provider = provider();
    added(&provider, &device);
    let (mut remote, _events) = open(&provider);
    let media = Media {
        address: "https://203.0.113.7/live.m3u8".into(),
        format: "application/vnd.apple.mpegurl".into(),
        live: true,
        start_behind_ms: Some(5_000),
        ..Media::default()
    };
    remote.load(media).expect("loaded");
    let seeks = device.wait_for("SEEK", 2);
    assert_eq!(seeks[1]["currentTime"], 95.0);
    comes(&mut remote, |state| state.behind_ms == Some(5_000));
    thread::sleep(Duration::from_millis(1_500));
    assert_eq!(device.requests("SEEK").len(), 2);
}

#[test]
fn a_live_item_starts_as_far_behind_as_asked() {
    let device = Scripted::start();
    device.live_range(10.0, 100.0, true);
    let provider = provider();
    added(&provider, &device);
    let (mut remote, _events) = open(&provider);
    let media = Media {
        address: "https://203.0.113.7/live.mpd".into(),
        format: "application/dash+xml".into(),
        live: true,
        start_behind_ms: Some(5_000),
        ..Media::default()
    };
    remote.load(media).expect("loaded");
    let seek = &device.wait_for("SEEK", 1)[0];
    assert_eq!(seek["currentTime"], 95.0);
    assert!(device.requests("LOAD")[0].get("currentTime").is_none());
    let state = comes(&mut remote, |state| state.at_ms == Some(95_000));
    assert_eq!(state.behind_ms, Some(5_000));
    assert_eq!(state.live_moves, Some(true));
    // A seek that holds is not sent again.
    thread::sleep(Duration::from_millis(1_800));
    assert_eq!(device.requests("SEEK").len(), 1);
    remote.command(Command::LiveEdge).expect("to the newest");
    assert_eq!(device.requests("SEEK")[1]["currentTime"], 100.0);
}

/// The link is lost by `lose` and found again by `find`, with nothing sent that would disturb what plays.
fn lost_and_found(lose: impl Fn(&Scripted), find: impl Fn(&Scripted)) {
    let device = Scripted::start();
    let provider = provider();
    added(&provider, &device);
    let (mut remote, events) = open(&provider);
    remote.load(movie()).expect("loaded");
    lose(&device);
    event(&events, |e| matches!(e, Event::Away).then_some(()));
    let away = remote.state().expect_err("away");
    assert!(error::is_busy(&away), "{away:?}");
    assert!(remote.command(Command::Pause).is_err());
    find(&device);
    let back = event(&events, |e| match e {
        Event::Back(state) => Some(state),
        _ => None,
    });
    assert_eq!(back.phase, Phase::Playing);
    assert!(!back.by_others);
    assert_eq!(remote.state().expect("state").phase, Phase::Playing);
    assert_eq!(device.requests("LOAD").len(), 1);
    assert_eq!(device.requests("LAUNCH").len(), 1);
    assert!(device.requests("STOP").is_empty());
    remote.command(Command::Pause).expect("paused");
}

#[test]
fn a_dead_heartbeat_is_away_until_it_answers() {
    lost_and_found(|device| device.silent(true), |device| device.silent(false));
}

#[test]
fn a_link_that_drops_is_made_again() {
    lost_and_found(Scripted::drop_links, |_| {});
}

#[test]
fn a_frame_too_large_or_broken_ends_the_link() {
    lost_and_found(|device| device.send_raw(&[0xff; 4]), |_| {});
    lost_and_found(
        |device| device.send_raw(&[0, 0, 0, 3, 0x12, 0xff, 0x01]),
        |_| {},
    );
}

#[test]
fn a_device_that_does_not_come_back_ends_the_session() {
    let device = Scripted::start();
    let provider = Chromecast::builder()
        .search(false)
        .answer_timeout(Duration::from_millis(500))
        .ping_every(Duration::from_millis(100))
        .give_up_after(Duration::from_secs(1))
        .build();
    added(&provider, &device);
    let (mut remote, events) = open(&provider);
    device.vanish();
    event(&events, |e| matches!(e, Event::Away).then_some(()));
    event(&events, |e| matches!(e, Event::Gone).then_some(()));
    let gone = remote.state().expect_err("gone");
    assert_eq!(gone.status, Status::GUATIAO_ERR_GONE);
    assert!(remote.command(Command::Pause).is_err());
    assert!(remote.leave(true).is_err());
}

fn named(state: &RemoteState) -> Option<&str> {
    state.media.as_ref().and_then(|media| media.id.as_deref())
}

#[test]
fn a_recording_still_being_made_keeps_its_beginning() {
    let device = Scripted::start();
    device.live_range(0.0, 50.0, false);
    let provider = provider();
    added(&provider, &device);
    let (mut remote, _events) = open(&provider);
    let mut media = movie();
    media.live = true;
    media.length_ms = None;
    remote.load(media).expect("loaded");
    assert_eq!(remote.state().expect("state").live_moves, Some(false));
}

#[test]
fn an_item_is_loaded_paused_where_the_device_does_so() {
    for anyway in [false, true] {
        let device = Scripted::start();
        if anyway {
            device.begins_anyway();
        }
        let provider = provider();
        added(&provider, &device);
        let (mut remote, events) = open(&provider);
        let mut media = movie();
        media.paused = true;
        remote.load(media).expect("loaded");
        let state = remote.state().expect("state");
        let said = if anyway {
            Phase::Playing
        } else {
            Phase::Paused
        };
        assert_eq!(state.phase, said);
        assert_eq!(device.requests("LOAD")[0]["autoplay"], false);
        assert!(device.requests("SET_VOLUME").is_empty());
        // Nothing told the host it was paused before the device did.
        let early = events
            .try_iter()
            .any(|event| matches!(event, Event::Changed(state) if state.phase == Phase::Paused));
        assert_eq!(early, !anyway);
    }
}

#[test]
fn an_item_keeps_the_hosts_name_as_far_as_it_can_be_known() {
    for forgets in [false, true] {
        let device = Scripted::start();
        if forgets {
            device.forget_custom_data();
        }
        let provider = provider();
        added(&provider, &device);
        let (mut remote, events) = open(&provider);
        let mut media = movie();
        media.id = Some("night-12".into());
        remote.load(media).expect("loaded");
        assert_eq!(named(&remote.state().expect("state")), Some("night-12"));
        let sent = &device.requests("LOAD")[0]["media"]["customData"];
        assert_eq!(sent["cibucanItemId"], "night-12");

        device.drop_links();
        let back = event(&events, |e| match e {
            Event::Back(state) => Some(state),
            _ => None,
        });
        assert_eq!(named(&back), Some("night-12"));

        remote.leave(false).expect("left");
        let (mut again, _events) = open(&provider);
        let known = (!forgets).then_some("night-12");
        assert_eq!(named(&again.state().expect("state")), known);
    }
    let mut long = movie();
    long.id = Some("x".repeat(257));
    let device = Scripted::start();
    let provider = provider();
    added(&provider, &device);
    assert!(open(&provider).0.load(long).is_err());
}

#[test]
fn another_device_at_the_address_is_not_the_one_asked_for() {
    let device = Scripted::start();
    let provider = provider();
    added(&provider, &device);
    device.replaced(true);
    let before = device.received().len();
    let (send, _events) = mpsc::channel();
    let refused = provider.open(ID, Events(send).into_object());
    let refused = refused.expect_err("another device");
    assert_eq!(refused.status, Status::GUATIAO_ERR_NOT_FOUND);
    assert_eq!(device.received()[before..], ["CONNECT", "GET_DEVICE_INFO"]);

    device.replaced(false);
    let (mut remote, events) = open(&provider);
    remote.load(movie()).expect("loaded");
    device.replaced(true);
    let before = device.received().len();
    device.drop_links();
    event(&events, |e| matches!(e, Event::Away).then_some(()));
    device.wait_for("GET_DEVICE_INFO", 5);
    assert!(error::is_busy(&remote.state().expect_err("still away")));
    let said = device.received();
    assert!(
        said[before..]
            .iter()
            .all(|kind| kind == "CONNECT" || kind == "GET_DEVICE_INFO"),
        "{said:?}"
    );
    device.replaced(false);
    event(&events, |e| matches!(e, Event::Back(_)).then_some(()));
}

#[test]
fn a_load_answered_late_is_waited_for() {
    let device = Scripted::start();
    device.hold_loads();
    let provider = Chromecast::builder()
        .search(false)
        .answer_timeout(Duration::from_millis(400))
        .load_timeout(Duration::from_secs(10))
        .build();
    added(&provider, &device);
    let (mut remote, _events) = open(&provider);
    thread::scope(|scope| {
        scope.spawn(|| {
            device.wait_for("LOAD", 1);
            thread::sleep(Duration::from_millis(900));
            device.answer_load();
        });
        remote
            .load(movie())
            .expect("answered within the patience for a load");
    });
    assert_eq!(remote.state().expect("state").phase, Phase::Playing);
}

#[test]
fn an_item_given_up_does_not_fail_the_one_loaded_after_it() {
    let device = Scripted::start();
    let provider = provider();
    added(&provider, &device);
    let (mut remote, events) = open(&provider);
    remote.load(movie()).expect("the first");
    device.hold_loads();
    thread::scope(|scope| {
        scope.spawn(|| {
            device.wait_for("LOAD", 2);
            device.gives_up(1);
            device.fetches();
        });
        remote.load(movie()).expect("the second");
    });
    let state = remote.state().expect("state");
    assert_eq!((state.phase, state.failed), (Phase::Loading, None));
    device.answer_load();
    changed(&events, |state| state.phase == Phase::Playing);
    device.gives_up(2);
    changed(&events, |state| state.phase == Phase::Failed);
}

#[test]
fn a_load_not_yet_answered_is_loading_and_not_failed() {
    let device = Scripted::start();
    device.hold_loads();
    let provider = Chromecast::builder()
        .search(false)
        .load_timeout(Duration::from_millis(300))
        .build();
    added(&provider, &device);
    let (mut remote, events) = open(&provider);
    let waited = remote.load(movie()).expect_err("no answer yet");
    assert!(error::is_busy(&waited), "{waited:?}");
    let state = remote.state().expect("state");
    assert_eq!((state.phase, state.failed), (Phase::Loading, None));
    device.answer_load();
    changed(&events, |state| state.phase == Phase::Playing);
}

#[test]
fn what_the_network_announces_is_bounded() {
    let device = Scripted::start();
    let provider = provider();
    let record = |id: String, name: String| Record {
        name,
        addresses: vec!["192.168.9.40".parse().expect("an address")],
        port: 8009,
        txt: [
            ("id".to_string(), id),
            ("fn".to_string(), "Many".to_string()),
        ]
        .into(),
        ttl: None,
    };
    for n in 0..300 {
        let heard = record(format!("device-{n:03}"), format!("name-{n}"));
        provider.heard(&heard).expect("taken or passed over");
    }
    assert_eq!(provider.found().expect("found").receivers.len(), 256);
    added(&provider, &device);
    assert_eq!(provider.found().expect("found").receivers.len(), 257);

    for n in 0..10 {
        let heard = record("device-000".into(), format!("alias-{n}"));
        provider.heard(&heard).expect("taken or passed over");
    }
    // The first name and seven of these were kept: without them the device is gone.
    provider.lost("name-0");
    for n in 0..7 {
        provider.lost(&format!("alias-{n}"));
    }
    assert_eq!(provider.found().expect("found").receivers.len(), 256);
}

struct Lists(Arc<Mutex<Vec<Found>>>);

impl FoundEvents for Lists {
    fn changed(&mut self, found: Found) -> Result<(), ProviderError> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(found);
        Ok(())
    }
}

#[test]
fn a_watch_is_told_of_records_that_come_go_and_run_out() {
    let provider = provider();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let count = || seen.lock().unwrap_or_else(PoisonError::into_inner).len();
    let mut watch = provider
        .watch(Lists(Arc::clone(&seen)).into_object())
        .expect("watching");
    let record = Record {
        name: "Speaker-1._googlecast._tcp.local.".into(),
        addresses: vec!["192.168.9.30".parse().expect("an address")],
        port: 8009,
        txt: [("id", "abc123"), ("fn", "Hall"), ("ca", "4")]
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .into(),
        ttl: None,
    };
    // Nothing is told before the first `found`.
    provider.heard(&record).expect("heard");
    assert_eq!(count(), 0);
    let found = provider.found().expect("found");
    assert!(!found.looking && found.why.is_none());
    assert_eq!(found.receivers[0].id, "abc123");
    provider.lost(&record.name);
    assert_eq!(count(), 1);

    let mut short = record;
    short.ttl = Some(Duration::from_millis(100));
    provider.heard(&short).expect("heard");
    assert_eq!(count(), 2);
    let until = Instant::now() + Duration::from_secs(10);
    while count() < 3 {
        assert!(Instant::now() < until, "the record did not run out");
        thread::sleep(Duration::from_millis(20));
    }
    assert!(provider.found().expect("found").receivers.is_empty());
    watch.leave();
    short.ttl = None;
    provider.heard(&short).expect("heard");
    assert_eq!(count(), 3);
}
