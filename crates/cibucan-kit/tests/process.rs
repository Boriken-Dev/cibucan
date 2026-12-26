//! A session over a process that says things no text is made of.

use core::time::Duration;
use std::process::Command;
use std::time::Instant;

use cibucan_kit::ProcessSession;
use cibucan_media::kinds::{Session, readiness};
use cibucan_media::models::SessionInfo;

/// Set for this test's own program, run again as the process a session is over.
const NOISY: &str = "CIBUCAN_TEST_NOISY";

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
