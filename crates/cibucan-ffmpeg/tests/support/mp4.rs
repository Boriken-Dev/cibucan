//! What an MP4's boxes say, and how far its pictures are from its sound.

// Each test uses its own part of this.
#![allow(dead_code)]

use crate::broadcast;

fn number(mp4: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(mp4[at..at + 4].try_into().expect("four"))
}

/// The version of each run of samples in an MP4, and the least of the times its samples are shown after they are
/// decoded.
pub fn sample_runs(mp4: &[u8]) -> Vec<(u8, i64)> {
    let mut runs = Vec::new();
    for at in 4..mp4.len().saturating_sub(12) {
        if &mp4[at..at + 4] != b"trun" {
            continue;
        }
        let (version, flags) = (mp4[at + 4], number(mp4, at + 4) & 0x00ff_ffff);
        let mut entry =
            at + 12 + 4 * usize::from(flags & 0x1 != 0) + 4 * usize::from(flags & 0x4 != 0);
        let mut least = 0i64;
        for _ in 0..number(mp4, at + 8) {
            entry += [0x100, 0x200, 0x400]
                .iter()
                .filter(|bit| flags & **bit != 0)
                .count()
                * 4;
            if flags & 0x800 != 0 {
                let shown = number(mp4, entry);
                least = least.min(match version {
                    0 => i64::from(shown),
                    _ => i64::from(shown as i32),
                });
                entry += 4;
            }
        }
        runs.push((version, least));
    }
    runs
}

/// When the first sample of `track` is shown, in milliseconds, as the boxes of a fragmented MP4 say: its fragment's
/// time and its own offset.
pub fn shown_by_the_boxes(mp4: &[u8], track: u32) -> f64 {
    let found = |kind: &[u8], from: usize| {
        let at = mp4[from..].windows(4).position(|named| named == kind);
        from + at.expect("the box")
    };
    // A track's units of time, and then its first fragment.
    let mut header = found(b"mdhd", 0);
    for _ in 1..track {
        header = found(b"mdhd", header + 4);
    }
    let scale = f64::from(number(mp4, header + 16));
    let mut fragment = found(b"tfhd", 0);
    while number(mp4, fragment + 8) != track {
        fragment = found(b"tfhd", fragment + 4);
    }
    let time = found(b"tfdt", fragment);
    let begins = match mp4[time + 4] {
        1 => u64::from(number(mp4, time + 8)) << 32 | u64::from(number(mp4, time + 12)),
        _ => u64::from(number(mp4, time + 8)),
    };
    let run = found(b"trun", fragment);
    let flags = number(mp4, run + 4) & 0x00ff_ffff;
    let mut entry =
        run + 12 + 4 * usize::from(flags & 0x1 != 0) + 4 * usize::from(flags & 0x4 != 0);
    entry += [0x100, 0x200, 0x400]
        .iter()
        .filter(|bit| flags & **bit != 0)
        .count()
        * 4;
    let offset = match flags & 0x800 {
        0 => 0,
        _ => number(mp4, entry) as i32,
    };
    (begins as i64 + i64::from(offset)) as f64 * 1000.0 / scale
}

/// How far, in milliseconds, each picture of `read` is from where it was sent against the sound: `heard` is when the
/// sound began, as sent.
pub fn off_the_sound(read: &broadcast::Read, heard: i64) -> f64 {
    let first = read.sounds[0]
        .times_ms
        .iter()
        .copied()
        .fold(f64::MAX, f64::min);
    let off = read.seen.iter().map(|seen| {
        let sent = broadcast::BEGINS_90K + seen.number * broadcast::PICTURE_90K;
        (seen.at_ms - first) - (sent - heard) as f64 / 90.0
    });
    off.fold(
        0.0,
        |worst: f64, off| if off.abs() > worst.abs() { off } else { worst },
    )
}
