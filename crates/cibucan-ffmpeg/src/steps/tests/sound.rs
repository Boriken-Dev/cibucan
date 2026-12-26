//! Sound of more than four channels: interleaved in one part, its speakers said, mixed down by them.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use cibucan::guatiao::Map;
use cibucan::model::{Described, Limit, Open, compare};
use cibucan::unit::{Unit, unit_of_vec};
use cibucan_media::forms::{PACKETS, SoundDescription, TimeBase, speaker};

use super::super::parts::{Asked, Decode, Encode};
use super::super::run_part;
use super::{drive, library, tracks_of};

const SIDE: [&str; 6] = ["FL", "FR", "FC", "LFE", "SL", "SR"];
const BACK: [&str; 6] = ["FL", "FR", "FC", "LFE", "BL", "BR"];
const SEVEN: [&str; 8] = ["FL", "FR", "FC", "LFE", "BL", "BR", "SL", "SR"];

/// `blocks` of 1536 samples at 48 kHz on `speakers`, interleaved 32-bit floats: a tone of 1 kHz on `loud` alone.
pub(super) fn tone(speakers: &[&str], loud: &str, blocks: i64) -> (Map, Vec<Unit>) {
    let channels = speakers.len();
    let at = speakers
        .iter()
        .position(|named| *named == loud)
        .expect("a speaker of these");
    let mut units = Vec::new();
    for block in 0..blocks {
        let mut bytes = Vec::with_capacity(1536 * channels * 4);
        for n in 0..1536 {
            let t = (block * 1536 + n) as f32 / 48_000.0;
            for channel in 0..channels {
                let sample = if channel == at {
                    (t * 1000.0 * core::f32::consts::TAU).sin() * 0.5
                } else {
                    0.0
                };
                bytes.extend_from_slice(&sample.to_le_bytes());
            }
        }
        let mut unit = unit_of_vec(bytes);
        unit.set_place(block * 1536, 1536);
        units.push(unit);
    }
    let description = SoundDescription {
        sample_rate: 48_000,
        channels: channels as u32,
        bytes: 4,
        planar: false,
        format: Some("f32".to_string()),
        time_base: Some(TimeBase::of(1, 48_000)),
        speakers: Some(speakers.iter().map(ToString::to_string).collect()),
    };
    (description.to_map(), units)
}

/// The loudness of each channel of 32-bit float sound, planar or not.
pub(super) fn levels(description: &Map, units: &[Unit]) -> Vec<f64> {
    let sound = SoundDescription::of(description).expect("sound");
    assert_eq!(sound.format.as_deref(), Some("f32"), "{sound:?}");
    let channels = sound.channels as usize;
    let mut sums = alloc::vec![0.0_f64; channels];
    let mut count = 0_usize;
    for unit in units {
        let samples = |part: usize| -> Vec<f32> {
            unit.bytes(part)
                .expect("in memory")
                .as_chunks::<4>()
                .0
                .iter()
                .map(|bytes| f32::from_le_bytes(*bytes))
                .collect()
        };
        if sound.planar {
            for (channel, sum) in sums.iter_mut().enumerate() {
                let samples = samples(channel);
                *sum += samples.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>();
                if channel == 0 {
                    count += samples.len();
                }
            }
        } else {
            let samples = samples(0);
            for frame in samples.chunks_exact(channels) {
                for (sum, s) in sums.iter_mut().zip(frame) {
                    *sum += f64::from(*s).powi(2);
                }
                count += 1;
            }
        }
    }
    sums.iter()
        .map(|sum| (sum / count.max(1) as f64).sqrt())
        .collect()
}

fn encoded(encoder: &str, speakers: &[&str], loud: &str) -> (Map, Vec<Unit>) {
    let (description, units) = tone(speakers, loud, 60);
    let mut encode = Encode::new(encoder, false, Asked::default());
    let (packets, described) = run_part(&mut encode, &description, units).expect("encoded");
    (described.expect("packets described"), packets)
}

fn decoded(description: &Map, packets: Vec<Unit>) -> (Map, Vec<Unit>) {
    let mut decode = Decode::new(None);
    let (units, described) = run_part(&mut decode, description, packets).expect("decoded");
    (described.expect("sound described"), units)
}

fn speakers_of(description: &Map) -> Option<Vec<String>> {
    SoundDescription::of(description).and_then(|sound| sound.speakers)
}

/// Decoded to stereo, encoded to AAC and joined in one run; split and decoded again: each channel's loudness.
fn mixed_to_stereo(packets_described: &Map, packets: Vec<Unit>) -> Vec<f64> {
    let open = Open {
        edges: [
            "decode.sound",
            "filter.sound",
            "encode.aac",
            "join.audio/mp4",
        ]
        .iter()
        .map(ToString::to_string)
        .collect(),
        inputs: alloc::vec![Described {
            form: PACKETS.to_string(),
            description: packets_described.clone(),
        }],
        holds: alloc::vec![alloc::vec![Limit::new("channels", compare::EXACTLY, 2_u64)]],
        ..Open::default()
    };
    let run = library()
        .open(&open, alloc::sync::Arc::new(|| {}))
        .expect("opens");
    let (chunks, _) = drive(run, packets);
    let bytes: Vec<u8> = chunks
        .iter()
        .flat_map(|unit| unit.bytes(0).unwrap_or(&[]).to_vec())
        .collect();
    let (described, packets) = tracks_of(&bytes).into_iter().next().expect("a track");
    let (sound, units) = decoded(&described, packets);
    assert_eq!(
        speakers_of(&sound).as_deref(),
        Some(&["FL".to_string(), "FR".to_string()][..])
    );
    levels(&sound, &units)
}

#[test]
fn six_channels_are_decoded_interleaved_with_its_speakers_and_mixed_down_by_them() {
    cibucan::testing::within(600, || {
        // AC-3 carries its surrounds as side speakers; AAC's 5.1 has them at the back: the two are said apart.
        for (encoder, speakers, surround) in [("ac3", SIDE, "SL"), ("aac", BACK, "BL")] {
            let (described, packets) = encoded(encoder, &speakers, "FC");
            let (sound, units) = decoded(&described, packets);
            let said = SoundDescription::of(&sound).expect("sound");
            assert_eq!(
                (said.channels, said.planar),
                (6, false),
                "one part, interleaved: {said:?}"
            );
            assert_eq!(
                said.speakers,
                Some(speakers.iter().map(ToString::to_string).collect())
            );
            let heard = levels(&sound, &units);
            assert!(
                heard[2] > 0.2
                    && heard
                        .iter()
                        .enumerate()
                        .all(|(at, level)| at == 2 || *level < 0.05),
                "{heard:?}"
            );

            // The centre is heard on both sides alike; a surround on its own side.
            let (described, packets) = encoded(encoder, &speakers, "FC");
            let stereo = mixed_to_stereo(&described, packets);
            assert!(
                stereo[0] > 0.1 && (stereo[0] - stereo[1]).abs() < 0.02,
                "{stereo:?}"
            );
            let (described, packets) = encoded(encoder, &speakers, surround);
            let stereo = mixed_to_stereo(&described, packets);
            assert!(
                stereo[0] > 0.1 && stereo[1] < 0.02,
                "{surround}: {stereo:?}"
            );
        }
    });
}

#[test]
fn aac_of_eight_channels_is_decoded_and_mixed_down_by_its_speakers() {
    cibucan::testing::within(600, || {
        let (described, packets) = encoded("aac", &SEVEN, speaker::BACK_RIGHT);
        let (sound, units) = decoded(&described, packets);
        let said = SoundDescription::of(&sound).expect("sound");
        assert_eq!((said.channels, said.planar), (8, false), "{said:?}");
        assert_eq!(
            said.speakers,
            Some(SEVEN.iter().map(ToString::to_string).collect())
        );
        let heard = levels(&sound, &units);
        assert!(heard[5] > 0.2, "{heard:?}");
        let (described, packets) = encoded("aac", &SEVEN, speaker::BACK_RIGHT);
        let stereo = mixed_to_stereo(&described, packets);
        assert!(stereo[1] > 0.1 && stereo[0] < 0.02, "{stereo:?}");
    });
}
