//! A conversion that fails goes on on the next candidate: given again what it was given when nothing was handed on
//! yet, and from the same time, by asking for its input again, when something was.

extern crate alloc;

use alloc::sync::Arc;
use core::time::Duration;
use std::sync::Mutex;

use cibucan_kit::mpegts::TsTracker;
use cibucan_kit::{Fallback, Tracker};
use cibucan_media::guatiao::library::{Object, ProviderError};
use cibucan_media::models::Media;
use cibucan_media::testing::drive;
use cibucan_media::testing::mocks::Copying;
use cibucan_media::{Session, SessionInfo, error, readiness};

const TS: &str = "video/mp2t";

fn packet(pid: u16, starts: bool, counter: u8, payload: &[u8]) -> Vec<u8> {
    let mut packet = vec![
        0x47,
        (u8::from(starts) << 6) | (pid >> 8) as u8,
        pid as u8,
        0x10 | (counter & 0x0f),
    ];
    packet.extend_from_slice(payload);
    packet.resize(188, 0xff);
    packet
}

fn section(table: u8, body: &[u8]) -> Vec<u8> {
    let length = 5 + body.len() + 4;
    let mut bytes = vec![0x00, table, 0xb0 | (length >> 8) as u8, length as u8];
    bytes.extend_from_slice(&[0x00, 0x01, 0xc1, 0x00, 0x00]);
    bytes.extend_from_slice(body);
    bytes.extend_from_slice(&[0, 0, 0, 0]);
    bytes
}

/// A transport stream of MPEG-2 video from `from_ms` to `to_ms`, a picture a second, one a decoder can begin at
/// every two seconds of the clock.
fn stream(from_ms: u64, to_ms: u64) -> Vec<u8> {
    let mut bytes = packet(0, true, 0, &section(0x00, &[0x00, 0x01, 0xf0, 0x00]));
    bytes.extend(packet(
        0x1000,
        true,
        0,
        &section(
            0x02,
            &[0xe1, 0x00, 0xf0, 0x00, 0x02, 0xe1, 0x00, 0xf0, 0x00],
        ),
    ));
    for (counter, time) in (from_ms..to_ms).step_by(1000).enumerate() {
        let ticks = time * 90;
        let stamp = [
            0x21 | ((ticks >> 30) as u8 & 0x07) << 1,
            (ticks >> 22) as u8,
            ((ticks >> 15) as u8 & 0x7f) << 1 | 1,
            (ticks >> 7) as u8,
            (ticks as u8 & 0x7f) << 1 | 1,
        ];
        let mut payload = vec![0, 0, 1, 0xe0, 0, 0, 0x80, 0x80, 5];
        payload.extend_from_slice(&stamp);
        let key = time % 2000 == 0;
        payload.extend_from_slice(if key {
            &[0, 0, 1, 0xb3]
        } else {
            &[0, 0, 1, 0x00]
        });
        bytes.extend(packet(0x100, true, counter as u8, &payload));
        bytes.extend(packet(0x100, false, counter as u8, &[7; 32]));
    }
    bytes
}

/// The times a decoder can begin at in a transport stream, in order.
fn begins(stream: &[u8]) -> Vec<u64> {
    let mut tracker = TsTracker::new();
    tracker.push(stream);
    tracker
        .cuts()
        .iter()
        .filter_map(|(_, time)| *time)
        .collect()
}

/// A session that copies, and fails once so much of its output has been read.
struct Failing {
    inner: Copying,
    read: usize,
    after: usize,
    why: fn(&str) -> ProviderError,
}

impl Session for Failing {
    fn poll(&mut self, interest: u32, timeout_ms: u32) -> Result<u32, ProviderError> {
        if self.read >= self.after {
            return Err((self.why)("the device stopped"));
        }
        self.inner.poll(interest, timeout_ms)
    }
    fn read(&mut self, dst: &mut [u8]) -> Result<i64, ProviderError> {
        let room = (self.after - self.read).min(dst.len());
        let got = self.inner.read(&mut dst[..room])?;
        self.read += got as usize;
        Ok(got)
    }
    fn write(&mut self, src: &[u8]) -> Result<i64, ProviderError> {
        self.inner.write(src)
    }
    fn end_input(&mut self) -> Result<(), ProviderError> {
        self.inner.end_input()
    }
    fn info(&mut self) -> Result<SessionInfo, ProviderError> {
        self.inner.info()
    }
    fn close(&mut self) -> Result<(), ProviderError> {
        self.inner.close()
    }
}

fn copying() -> Copying {
    Copying::new(
        Media {
            format: TS.to_string(),
            ..Media::default()
        },
        None,
        64 * 1024 * 1024,
    )
}

type Told = Arc<Mutex<Vec<(String, Option<u64>)>>>;

/// A fallback over `gpu`, which fails after `after` bytes of output, then `software`, which does not; and the opens
/// and failures it told of.
fn fallback(after: usize, input_again: bool) -> (Fallback, Told, Arc<Mutex<Vec<String>>>) {
    failing_with(error::gone, after, input_again)
}

/// As [`fallback`], with the error `gpu` fails with.
fn failing_with(
    why: fn(&str) -> ProviderError,
    after: usize,
    input_again: bool,
) -> (Fallback, Told, Arc<Mutex<Vec<String>>>) {
    let opened: Told = Arc::default();
    let failed: Arc<Mutex<Vec<String>>> = Arc::default();
    let (opens, fails) = (Arc::clone(&opened), Arc::clone(&failed));
    let session = Fallback::open(
        vec![
            "busy".to_string(),
            "gpu".to_string(),
            "software".to_string(),
        ],
        TS,
        input_again,
        Box::new(
            move |candidate: &str, at: Option<u64>| -> Result<Object<dyn Session>, ProviderError> {
                opens.lock().unwrap().push((candidate.to_string(), at));
                match candidate {
                    "busy" => Err(error::busy("every place is taken")),
                    "gpu" => Ok(Failing {
                        inner: copying(),
                        read: 0,
                        after,
                        why,
                    }
                    .into_object()),
                    _ => Ok(copying().into_object()),
                }
            },
        ),
        Box::new(move |candidate: &str, _why: &str| {
            fails.lock().unwrap().push(candidate.to_string())
        }),
    )
    .expect("one opens");
    (session, opened, failed)
}

#[test]
fn a_device_that_fails_before_anything_was_handed_on_is_replaced_unseen() {
    let input = stream(0, 20_000);
    let (mut session, opened, failed) = fallback(0, false);
    let output = drive(&mut session, &input, Duration::from_secs(10)).expect("converted");
    assert_eq!(output, input);
    assert_eq!(session.current(), "software");
    // Busy is no failure: it is not told of, and is not left out of later opens.
    assert_eq!(*failed.lock().unwrap(), ["gpu"]);
    assert_eq!(
        opened
            .lock()
            .unwrap()
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["busy", "gpu", "software"]
    );
}

#[test]
fn a_device_that_fails_part_of_the_way_is_gone_on_from_the_same_time() {
    let input = stream(0, 20_000);
    // A third of the way through.
    let (mut session, opened, failed) = fallback(input.len() / 3, true);
    let mut output = Vec::new();
    let mut buffer = vec![0u8; 4096];
    let mut written = false;
    let mut asked = None;
    for _ in 0..10_000 {
        if !written {
            assert_eq!(session.write(&input).expect("taken") as usize, input.len());
            session.end_input().expect("ended");
            written = true;
        }
        let ready = session.poll(readiness::READABLE, 10).expect("polls");
        if ready & readiness::AGAIN != 0 {
            let again = session.info().expect("info").again.expect("where from");
            assert_eq!(again.axis, "time");
            // The host gives it again from a place a little before: a cue.
            let begins_at = again.start - 1000;
            session.again(begins_at).expect("goes on");
            asked = Some(again.start);
            let rest = stream(begins_at, 20_000);
            assert_eq!(session.write(&rest).expect("taken") as usize, rest.len());
            session.end_input().expect("ended");
            continue;
        }
        if ready & readiness::READABLE != 0 {
            let got = session.read(&mut buffer).expect("read") as usize;
            output.extend_from_slice(&buffer[..got]);
        } else if ready & readiness::ENDED != 0 {
            break;
        }
    }
    let asked = asked.expect("it asked for its input again");
    assert_eq!(
        asked % 2000,
        0,
        "from a place a decoder can begin at: {asked}"
    );
    assert_eq!(*failed.lock().unwrap(), ["gpu"]);
    assert_eq!(
        opened.lock().unwrap().last(),
        Some(&("software".to_string(), Some(asked - 1000)))
    );
    // Every place to begin at, once and in order: nothing lost and nothing twice.
    assert_eq!(
        begins(&output),
        (0..20_000).step_by(2000).collect::<Vec<u64>>()
    );
}

#[test]
fn a_clock_that_went_back_ends_the_session_and_blames_no_device() {
    let input = stream(0, 20_000);
    let after = input.len() / 3;
    let (mut session, opened, failed) = failing_with(error::clock_went_back, after, true);
    let (mut output, mut buffer) = (Vec::new(), vec![0u8; 4096]);
    let mut written = false;
    let why = loop {
        match session.poll(readiness::READABLE | readiness::WRITABLE, 1000) {
            Ok(state) if state & readiness::READABLE != 0 => {
                let got = session.read(&mut buffer).expect("read") as usize;
                output.extend_from_slice(&buffer[..got]);
            }
            Ok(state) if state & readiness::WRITABLE != 0 && !written => {
                assert_eq!(session.write(&input).expect("taken") as usize, input.len());
                written = true;
            }
            Ok(state) => assert_eq!(state & (readiness::ENDED | readiness::AGAIN), 0),
            Err(why) => break why,
        }
    };
    assert!(error::is_clock_went_back(&why), "{why:?}");
    // All the conversion made, the piece it had not finished with it.
    assert!(
        output == input[..after],
        "{} of {after} bytes",
        output.len()
    );
    assert!(failed.lock().unwrap().is_empty());
    assert_eq!(opened.lock().unwrap().len(), 2, "no other was opened");
    assert_eq!(
        session.poll(readiness::READABLE, 0).expect("over"),
        readiness::ENDED
    );
}

#[test]
fn without_the_input_again_a_failure_part_of_the_way_ends_the_session_with_why() {
    let input = stream(0, 20_000);
    let (mut session, _, failed) = fallback(input.len() / 3, false);
    let ended = drive(&mut session, &input, Duration::from_secs(10)).expect_err("it failed");
    assert!(ended.contains("could not go on elsewhere"), "{ended}");
    assert_eq!(*failed.lock().unwrap(), ["gpu"]);
}

#[test]
fn a_format_that_is_not_cut_is_handed_on_as_it_comes() {
    assert!(Tracker::for_format("video/x-matroska").is_none());
    assert!(Tracker::for_format(TS).is_some());
}

/// A session that takes everything and gives nothing, ever: a device that stopped answering.
struct Stuck;

impl Session for Stuck {
    fn poll(&mut self, interest: u32, _timeout_ms: u32) -> Result<u32, ProviderError> {
        Ok(interest & readiness::WRITABLE)
    }
    fn read(&mut self, _dst: &mut [u8]) -> Result<i64, ProviderError> {
        Ok(0)
    }
    fn write(&mut self, src: &[u8]) -> Result<i64, ProviderError> {
        Ok(src.len() as i64)
    }
    fn end_input(&mut self) -> Result<(), ProviderError> {
        Ok(())
    }
    fn info(&mut self) -> Result<SessionInfo, ProviderError> {
        Ok(SessionInfo::default())
    }
    fn close(&mut self) -> Result<(), ProviderError> {
        Ok(())
    }
}

/// Each failure told: the candidate, and why.
type Failures = Arc<Mutex<Vec<(String, String)>>>;

/// A fallback over `stuck`, then `software`, giving up after `quiet`; and each failure told, with why.
fn stuck_first(quiet: Duration) -> (Fallback, Failures) {
    let failed: Failures = Arc::default();
    let fails = Arc::clone(&failed);
    let session = Fallback::open(
        vec!["stuck".to_string(), "software".to_string()],
        TS,
        false,
        Box::new(
            |candidate: &str, _at: Option<u64>| -> Result<Object<dyn Session>, ProviderError> {
                Ok(match candidate {
                    "stuck" => Stuck.into_object(),
                    _ => copying().into_object(),
                })
            },
        ),
        Box::new(move |candidate: &str, why: &str| {
            fails
                .lock()
                .unwrap()
                .push((candidate.to_string(), why.to_string()))
        }),
    )
    .expect("one opens")
    .quiet_for(quiet);
    (session, failed)
}

#[test]
fn a_device_that_gives_nothing_while_it_takes_input_is_left_for_the_next() {
    let input = stream(0, 20_000);
    let (mut session, failed) = stuck_first(Duration::from_millis(300));
    let output = drive(&mut session, &input, Duration::from_secs(20)).expect("converted");
    assert_eq!(output, input);
    assert_eq!(session.current(), "software");
    let failed = failed.lock().unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].0, "stuck");
    assert!(
        failed[0].1.contains("gave nothing for 0.3 s"),
        "{}",
        failed[0].1
    );
}

#[test]
fn the_quiet_time_passing_wakes_a_caller_that_waits_on_its_signal() {
    let input = stream(0, 2_000);
    let (mut session, _) = stuck_first(Duration::from_millis(300));
    let (woken, wakes) = std::sync::mpsc::channel::<()>();
    let woken = Mutex::new(woken);
    session
        .signal(cibucan::flow::signal(move || {
            let _ = woken.lock().unwrap().send(());
        }))
        .expect("taken");
    assert_eq!(session.write(&input).expect("taken") as usize, input.len());
    session.end_input().expect("ended");
    assert_eq!(
        session.poll(readiness::READABLE, 0).expect("polls") & readiness::READABLE,
        0
    );
    // Nothing else wakes the caller: the alarm does, once the time passed.
    let begun = std::time::Instant::now();
    let mut woken_late = false;
    while wakes.recv_timeout(Duration::from_secs(10)).is_ok() {
        if begun.elapsed() >= Duration::from_millis(300) {
            woken_late = true;
            break;
        }
    }
    assert!(woken_late, "the alarm woke the caller once the time passed");
    session.poll(readiness::READABLE, 0).expect("polls");
    assert_eq!(session.current(), "software");
}

/// A conversion that gives nothing until it has `hold` bytes, or its input ended: an encoder that needs a few
/// pictures before its first packet.
struct Holding {
    inner: Copying,
    waiting: Vec<u8>,
    hold: usize,
}

impl Session for Holding {
    fn poll(&mut self, interest: u32, timeout_ms: u32) -> Result<u32, ProviderError> {
        self.inner.poll(interest, timeout_ms)
    }
    fn read(&mut self, dst: &mut [u8]) -> Result<i64, ProviderError> {
        self.inner.read(dst)
    }
    fn write(&mut self, src: &[u8]) -> Result<i64, ProviderError> {
        self.waiting.extend_from_slice(src);
        if self.waiting.len() >= self.hold {
            let waiting = core::mem::take(&mut self.waiting);
            assert_eq!(self.inner.write(&waiting)?, waiting.len() as i64);
        }
        Ok(src.len() as i64)
    }
    fn end_input(&mut self) -> Result<(), ProviderError> {
        let waiting = core::mem::take(&mut self.waiting);
        self.inner.write(&waiting)?;
        self.inner.end_input()
    }
    fn info(&mut self) -> Result<SessionInfo, ProviderError> {
        self.inner.info()
    }
    fn close(&mut self) -> Result<(), ProviderError> {
        self.inner.close()
    }
}

#[test]
fn a_source_that_pauses_longer_than_the_quiet_time_keeps_its_conversion() {
    let input = stream(0, 20_000);
    let failed: Failures = Arc::default();
    let fails = Arc::clone(&failed);
    let mut session = Fallback::open(
        vec!["gpu".to_string(), "software".to_string()],
        TS,
        false,
        Box::new(
            |_candidate: &str, _at: Option<u64>| -> Result<Object<dyn Session>, ProviderError> {
                Ok(Holding {
                    inner: copying(),
                    waiting: Vec::new(),
                    hold: 4096,
                }
                .into_object())
            },
        ),
        Box::new(move |candidate: &str, why: &str| {
            fails
                .lock()
                .unwrap()
                .push((candidate.to_string(), why.to_string()))
        }),
    )
    .expect("one opens")
    .quiet_for(Duration::from_millis(200));
    // One packet, then nothing for three times the quiet time, while the session is polled as a pump polls it.
    assert_eq!(session.write(&input[..188]).expect("taken"), 188);
    let paused = std::time::Instant::now();
    while paused.elapsed() < Duration::from_millis(600) {
        let ready = session
            .poll(readiness::READABLE | readiness::WRITABLE, 20)
            .expect("polls");
        assert_ne!(ready & readiness::WRITABLE, 0, "it takes input");
        std::thread::sleep(Duration::from_millis(20));
    }
    // The source comes again: the same conversion takes it, and gives all of it.
    let output = drive(&mut session, &input[188..], Duration::from_secs(10)).expect("converted");
    assert_eq!(output, input);
    assert_eq!(session.current(), "gpu");
    assert!(
        failed.lock().unwrap().is_empty(),
        "{:?}",
        failed.lock().unwrap()
    );
}
