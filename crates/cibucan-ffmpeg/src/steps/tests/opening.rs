//! A device proved apart is opened in this process only when a step here first uses it, once, under the proofs'
//! deadline; one that does not open then fails the run that uses it in words.

use alloc::string::ToString;
use alloc::sync::Arc;
use core::time::Duration;
use std::time::Instant;

use cibucan::model::{Described, Open};
use cibucan_media::forms::PACKETS;

use super::super::{DeviceFound, Found, Library, Pipeline};

/// A library that found one device of `kind`, opened by `open`, within a second.
fn with_device(kind: &str, open: super::super::Opener) -> Library {
    let mut device = DeviceFound::new(kind, None, alloc::vec!["h264".to_string()]);
    device.open = open;
    let found = Found {
        devices: alloc::vec![device],
        ..Found::default()
    };
    let library = Library {
        deadline: Some(Duration::from_secs(1)),
        ..Library::default()
    };
    let _ = library.all.set(Arc::new(Ok(found)));
    library
}

fn decode_on(kind: &str) -> Open {
    Open {
        edges: alloc::vec![format!("decode.{kind}")],
        inputs: alloc::vec![Described::new(PACKETS)],
        ..Open::default()
    }
}

#[test]
fn a_device_that_does_not_open_in_its_deadline_fails_the_run_that_uses_it_in_words() {
    cibucan::testing::within(60, || {
        let library = with_device("d3d11va", |_, _| {
            loop {
                std::thread::park();
            }
        });
        // Found, and not opened by finding.
        let found = library.found().expect("found");
        assert!(!found.devices[0].opened());
        let began = Instant::now();
        let refused = Pipeline::open(&library, &decode_on("d3d11va"), Arc::new(|| {}))
            .expect_err("the device does not open");
        assert!(
            refused.message().contains("did not open in 1 s"),
            "{}",
            refused.message()
        );
        assert!(began.elapsed() < Duration::from_secs(10));
        // Tried once: the next run that uses it is refused at once, with the same words.
        let again = Instant::now();
        let refused = Pipeline::open(&library, &decode_on("d3d11va"), Arc::new(|| {}))
            .expect_err("still not open");
        assert!(refused.message().contains("did not open in 1 s"));
        assert!(again.elapsed() < Duration::from_millis(500));
    });
}

#[test]
fn a_device_that_refuses_to_open_says_why() {
    let library = with_device("d3d11va", |_, _| Err("no adapter".to_string()));
    let refused = Pipeline::open(&library, &decode_on("d3d11va"), Arc::new(|| {}))
        .expect_err("the device does not open");
    assert!(
        refused.message().contains("did not open: no adapter"),
        "{}",
        refused.message()
    );
}

#[test]
fn a_device_proved_here_is_opened_when_a_step_first_uses_it_and_once() {
    cibucan::testing::within(600, || {
        let library = Library::proving(None, super::super::DEADLINE);
        let found = library.found().expect("found");
        let Some(device) = found.devices.first() else {
            eprintln!("no device proved itself here: nothing to open");
            return;
        };
        assert!(found.devices.iter().all(|device| !device.opened()));
        let kind = device.kind.clone();
        let first = library.device(&kind).expect("it opens");
        assert!(found.devices[0].opened());
        let second = library.device(&kind).expect("it is open");
        assert!(Arc::ptr_eq(&first, &second), "opened once");
    });
}

#[test]
fn on_threads_of_this_process_only_what_is_asked_for_is_proved() {
    cibucan::testing::within(600, || {
        let library = Library::proving(None, super::super::DEADLINE);
        let proved = |name: &str| library.proved(&library.proof_of(name, true));
        let edges = library.edges().expect("edges").edges;
        if !edges.iter().any(|edge| edge.name == "encode.mpeg4") {
            eprintln!("the libraries here lack `mpeg4`");
            return;
        }
        assert!(edges.iter().any(|edge| edge.name == "encode.mpeg2video"));
        // Listed, and not proved to be.
        assert!(!proved("mpeg4"));
        assert_eq!(library.encodes_pictures("mpeg4"), Ok(true));
        assert!(proved("mpeg4"));
        assert!(library.found().expect("found").encoders.len() > 1);
    });
}
