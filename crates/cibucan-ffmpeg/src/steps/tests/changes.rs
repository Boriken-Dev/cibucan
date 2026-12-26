//! A size that changes in the stream: each picture is compared with what was said, and a change is told before
//! the first picture of the new one.

use alloc::vec::Vec;

use super::{Bytes, drive_said, run_of, size_of, two_sizes};

#[test]
fn a_decoder_tells_a_new_size_in_its_place_for_h264_and_mpeg2() {
    cibucan::testing::within(600, || {
        for encoder in [super::h264_encoder().as_str(), "mpeg2video"] {
            let stream = two_sizes(encoder);
            let (pictures, said) = drive_said(
                run_of(&["split", "decode"], Vec::new()),
                Bytes::of(&stream).0.into_iter().rev().collect(),
            )
            .expect("decoded");
            // FFmpeg's MPEG-2 decoder lets go of the picture it holds when the sequence changes, as `ffmpeg` does.
            let first = if encoder == "mpeg2video" { 49 } else { 50 };
            assert_eq!(pictures.len(), first + 50, "{encoder}");
            let said: Vec<(usize, (u32, u32))> =
                said.iter().map(|(at, map)| (*at, size_of(map))).collect();
            assert_eq!(said, [(0, (320, 240)), (first, (160, 120))], "{encoder}");
        }
    });
}
