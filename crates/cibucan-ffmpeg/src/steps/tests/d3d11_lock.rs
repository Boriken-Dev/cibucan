//! One lock on a Direct3D 11 device: a receiver that sets state and draws in a loop, holding
//! `ID3D11Multithread::Enter` as `surface::D3D11` asks, while the decoder runs on the same device and its pictures
//! are copied off it. FFmpeg takes the same lock, never while the receiver holds it, and each finds its own state.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use super::super::sample::{self, Sample};
use super::{Bytes, drive_said, library, run_of};
use crate::raw::lock_seen;

#[test]
fn a_receiver_and_the_decoder_hold_one_lock_on_a_d3d11_device() {
    cibucan::testing::within(600, || {
        let Some(device) = library().device("d3d11va") else {
            eprintln!("no D3D11 device here: the lock is unproved");
            return;
        };
        let made = sample::make(
            library(),
            &Sample {
                pictures: 150,
                sound: false,
                busy: true,
                ..Sample::new("video/mp4", 1280, 720)
            },
        )
        .expect("a sample");

        let taken_before = lock_seen::TAKEN.load(Ordering::SeqCst);
        let stop = Arc::new(AtomicBool::new(false));
        let receiver = {
            let device = Arc::clone(&device);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let (mut turns, mut lost) = (0u32, 0u32);
                while !stop.load(Ordering::SeqCst) {
                    match device.receiver_turn_for_test(turns) {
                        Some(true) => {}
                        Some(false) => lost += 1,
                        None => return None,
                    }
                    turns += 1;
                }
                Some((turns, lost))
            })
        };

        // Decoded on the device and copied off it as one run, each surface given back once copied.
        let (copied, said) = drive_said(
            run_of(&["split", "decode.d3d11va", "download.d3d11"], Vec::new()),
            Bytes::of(&made).0.into_iter().rev().collect(),
        )
        .expect("decoded and copied");
        assert_eq!(copied.len(), 150);
        assert_eq!(said.len(), 1);

        stop.store(true, Ordering::SeqCst);
        let (turns, lost) = receiver
            .join()
            .expect("the receiver ran")
            .expect("the receiver reached the device's context");
        let taken = lock_seen::TAKEN.load(Ordering::SeqCst) - taken_before;
        assert!(taken > 0, "FFmpeg took the device's own lock");
        assert_eq!(
            lock_seen::OVERLAPS.load(Ordering::SeqCst),
            0,
            "FFmpeg never held it while the receiver did"
        );
        assert!(
            turns > 10,
            "the receiver ran beside the decoder: {turns} turns"
        );
        assert_eq!(
            lost, 0,
            "the receiver found its own state each of {turns} turns"
        );
        eprintln!("{turns} turns of the receiver, FFmpeg took the lock {taken} times");
    });
}
