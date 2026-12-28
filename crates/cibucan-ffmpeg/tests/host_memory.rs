//! What finding what the machine has leaves in the host's process: with the worker, next to nothing. A program of its
//! own, since what is measured is the process's.

#![cfg(all(feature = "library", target_os = "linux"))]

use cibucan::Step;
use cibucan_ffmpeg::{FfmpegConfig, FfmpegStep};
use cibucan_media::{ByteConverter, Spec};

/// The megabytes this process holds in memory.
fn held() -> u64 {
    let said = std::fs::read_to_string("/proc/self/statm").expect("what the system says");
    let pages = said.split(' ').nth(1).and_then(|pages| pages.parse().ok());
    let pages: u64 = pages.expect("a count of pages");
    (pages * 4096) >> 20
}

#[test]
fn finding_what_the_machine_has_leaves_the_host_as_it_was() {
    let step = FfmpegStep::new(FfmpegConfig {
        mode: Some("worker".to_string()),
        worker: Some(env!("CARGO_BIN_EXE_cibucan-ffmpeg-worker").to_string()),
        ..FfmpegConfig::default()
    });
    let before = held();
    assert!(!step.edges().expect("edges").edges.is_empty());
    let session = step.converter().open(Spec {
        from: "video/mp2t; codecs=\"mp4v.61\"".to_string(),
        to: "video/mp2t; codecs=\"avc1\"".to_string(),
        ..Spec::default()
    });
    drop(session.expect("a session"));
    // Everything, not only what a conversion needs.
    let _ = step.converter().devices();
    assert!(!step.library().found().expect("found").encoders.is_empty());
    let more = held().saturating_sub(before);
    assert!(more < 20, "{more} MB more in the host's process");
}
