//! The contract suite passes on both mocks, a picture is planned and converted like a film, and the suite fails on
//! engines planted with the faults it exists to catch: a check is trusted only once it has been seen to fail.
#![cfg(feature = "testing")]

use core::time::Duration;

use cibucan_media::guatiao::library::{Object, ProviderError};
use cibucan_media::limits::{self, property};
use cibucan_media::models::{Abilities, Media, SessionInfo, Spec};
use cibucan_media::plan::{Accept, Request, plan, route};
use cibucan_media::testing::drive;
use cibucan_media::testing::mocks::{self, MockPictures, MockStreams, Picture};
use cibucan_media::testing::suite::{self, Case};
use cibucan_media::{ByteConverter, Limits, Session};

const WITHIN: Duration = Duration::from_secs(10);

fn streams_case() -> Case {
    Case {
        spec: MockStreams::spec(),
        input: (0..=255u8).cycle().take(300_000).collect(),
        within: WITHIN,
    }
}

fn pictures_case() -> Case {
    let (spec, input) = MockPictures::case(40, 30);
    Case {
        spec,
        input,
        within: WITHIN,
    }
}

#[test]
fn the_stream_mock_passes() {
    suite::converter(&MockStreams, &streams_case()).assert_ok();
}

#[test]
fn the_picture_mock_passes() {
    suite::converter(&MockPictures, &pictures_case()).assert_ok();
}

#[test]
fn a_picture_is_planned_opened_and_made_as_the_plan_said() {
    let input = mocks::pixmap(400, 300);
    let request = Request {
        input: Media {
            format: "image/x-portable-pixmap".to_string(),
            properties: Limits::new()
                .with(property::WIDTH, 400)
                .with(property::HEIGHT, 300),
        },
        accepts: vec![Accept {
            format: "image/*".to_string(),
            limits: Limits::new().with(limits::MAX_EDGE, 100),
        }],
        limits: Limits::new(),
        engines: vec![MockPictures.abilities().expect("abilities")],
    };
    let ways = plan(&request).expect("a plan");
    let way = &ways[0];
    assert_eq!(way.route, route::CONVERTED);
    let spec = way.spec.clone().expect("a conversion");
    let mut session = MockPictures.open(spec).expect("opened");
    let output = drive(&mut *session, &input, WITHIN).expect("made");
    let made = Picture::read(&output).expect("a graymap");
    assert_eq!((made.width, made.height), (100, 75));
    let info = session.info().expect("info");
    assert_eq!(info.output.properties, way.output.properties);
}

#[test]
fn the_stream_mock_copies_and_says_where_it_runs() {
    let mut spec = MockStreams::spec();
    spec.device = Some("mock:0".to_string());
    let mut session = MockStreams.open(spec).expect("opened");
    let input: Vec<u8> = (0..10_000u32).map(|n| n as u8).collect();
    let output = drive(&mut *session, &input, WITHIN).expect("copied");
    assert_eq!(output, input);
    assert_eq!(
        session.info().expect("info").device.as_deref(),
        Some("mock:0")
    );
}

/// An engine that is the stream mock but for one thing done wrong.
struct Planted {
    fault: &'static str,
}

impl ByteConverter for Planted {
    fn abilities(&self) -> Result<Abilities, ProviderError> {
        let mut abilities = MockStreams.abilities()?;
        if self.fault == "silent" {
            abilities.abilities.clear();
        }
        Ok(abilities)
    }

    fn open(&self, mut spec: Spec) -> Result<Object<dyn Session>, ProviderError> {
        if self.fault == "ignores limits" {
            spec.limits = Limits::new();
        }
        if self.fault == "buffers" {
            return Ok(mocks::Copying::new(Media::default(), None, usize::MAX).into_object());
        }
        let mut session = MockStreams.open(spec)?;
        if self.fault == "says another" {
            return Ok(Lying(session).into_object());
        }
        let _ = session.info();
        Ok(session)
    }
}

/// A session that says it makes something else.
struct Lying(Object<dyn Session>);

impl Session for Lying {
    fn poll(&mut self, interest: u32, timeout_ms: u32) -> Result<u32, ProviderError> {
        self.0.poll(interest, timeout_ms)
    }
    fn read(&mut self, dst: &mut [u8]) -> Result<i64, ProviderError> {
        self.0.read(dst)
    }
    fn write(&mut self, src: &[u8]) -> Result<i64, ProviderError> {
        self.0.write(src)
    }
    fn end_input(&mut self) -> Result<(), ProviderError> {
        self.0.end_input()
    }
    fn info(&mut self) -> Result<SessionInfo, ProviderError> {
        let mut info = self.0.info()?;
        info.output.format = "video/x-matroska".to_string();
        Ok(info)
    }
    fn close(&mut self) -> Result<(), ProviderError> {
        self.0.close()
    }
}

#[test]
fn the_suite_catches_each_fault_it_exists_for() {
    let caught = |fault: &'static str, check: &str| {
        let report = suite::converter(&Planted { fault }, &streams_case());
        assert!(report.broke(check), "{fault}: {:?}", report.failures());
    };
    caught("ignores limits", "a limit nobody knows is refused");
    caught(
        "buffers",
        "a streaming session nobody reads stops taking input",
    );
    caught(
        "says another",
        "a session says it makes what it was asked for",
    );
    caught("silent", "an engine that can do nothing says why");
}
