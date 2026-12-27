//! A session over a process that says things no text is made of.

use core::time::Duration;
use std::process::Command;
use std::time::Instant;

use cibucan_kit::ProcessSession;
use cibucan_media::error;
use cibucan_media::kinds::{Session, readiness};
use cibucan_media::models::SessionInfo;

/// Set for this test's own program, run again as the process a session is over.
const NOISY: &str = "CIBUCAN_TEST_NOISY";
/// The same, for the process that only leaves: its exit code.
const LEAVING: &str = "CIBUCAN_TEST_LEAVING";

/// The process: a line that is not UTF-8, far more than a pipe holds after it, then a word on standard output.
#[test]
fn noisy() {
    use std::io::Write;
    if std::env::var_os(NOISY).is_none() {
        return;
    }
    let mut stderr = std::io::stderr().lock();
    stderr.write_all(b"\xff\xfe not text\n").expect("said");
    for _ in 0..20_000 {
        stderr.write_all(b"one more line of many\n").expect("said");
    }
    stderr.write_all(b"the \xe9nd\n").expect("said");
    print!("done");
    std::process::exit(3);
}

/// The process: a word on standard output, then the exit code asked of it, its input never read.
#[test]
fn leaving() {
    let Some(code) = std::env::var(LEAVING)
        .ok()
        .and_then(|code| code.parse().ok())
    else {
        return;
    };
    print!("done");
    std::process::exit(code);
}

#[test]
fn an_exit_code_with_a_status_of_its_own_is_said_after_the_output() {
    let mut command = Command::new(std::env::current_exe().expect("this program"));
    command
        .args(["--exact", "leaving", "--nocapture"])
        .env(LEAVING, "86");
    let mut session = ProcessSession::spawn(command, SessionInfo::default())
        .expect("started")
        .failing_as(86, error::CLOCK_WENT_BACK.into());
    // Written to before and after it has gone.
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(2) {
        session.write(&[0; 4096]).expect("taken or not");
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut out = Vec::new();
    let failed = loop {
        assert!(began.elapsed() < Duration::from_secs(30), "no end");
        match session.poll(readiness::READABLE, 1000) {
            Ok(state) if state & readiness::READABLE != 0 => {
                let mut buffer = [0u8; 4096];
                let got = session.read(&mut buffer).expect("read");
                out.extend_from_slice(&buffer[..usize::try_from(got).expect("a count")]);
            }
            Ok(state) => assert_eq!(state & readiness::ENDED, 0, "it ended without why"),
            Err(why) => break why,
        }
    };
    assert!(String::from_utf8_lossy(&out).contains("done"));
    assert!(error::is_clock_went_back(&failed), "{failed:?}");
}

#[test]
fn a_process_that_says_what_is_not_text_is_still_heard_to_its_end() {
    let mut command = Command::new(std::env::current_exe().expect("this program"));
    command
        .args(["--exact", "noisy", "--nocapture"])
        .env(NOISY, "1");
    let mut session = ProcessSession::spawn(command, SessionInfo::default()).expect("started");
    session.end_input().expect("no input");
    let mut out = Vec::new();
    let mut failed = None;
    let until = Instant::now() + Duration::from_secs(30);
    while failed.is_none() {
        assert!(Instant::now() < until, "it waits for its words to be read");
        match session.poll(readiness::READABLE, 1000) {
            Ok(state) if state & readiness::READABLE != 0 => {
                let mut buffer = [0u8; 4096];
                let got = session.read(&mut buffer).expect("read");
                out.extend_from_slice(&buffer[..usize::try_from(got).expect("a count")]);
            }
            Ok(state) if state & readiness::ENDED != 0 => break,
            Ok(_) => {}
            Err(why) => failed = Some(why.message().to_string()),
        }
    }
    assert!(String::from_utf8_lossy(&out).contains("done"));
    let why = failed.expect("it ended with 3");
    assert!(why.contains("the \u{fffd}nd"), "{why}");
}
