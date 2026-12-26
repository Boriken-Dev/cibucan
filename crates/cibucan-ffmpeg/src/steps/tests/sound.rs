//! Sound of more than four channels: interleaved in one part, its speakers said, mixed down by them.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use cibucan::guatiao::Map;
use cibucan::model::{Described, Limit, Open, compare};
use cibucan::unit::{Unit, unit_of_vec};
use cibucan_media::forms::{PACKETS, PacketDescription, SoundDescription, TimeBase, speaker};

use super::super::parts::{Asked, Decode, Encode, Part};
use super::super::run_part;
use super::super::sample::{self, Sample};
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

#[test]
fn an_encoder_codes_sound_at_a_rate_it_takes_in_the_time_of_its_input() {
    cibucan::testing::within(600, || {
        // Opus knows no 44.1 kHz, and the pictures' clock counts the sound: a second is still one.
        let (description, units) = tone(&["FL", "FR"], "FL", 40);
        let mut said = SoundDescription::of(&description).expect("sound");
        said.sample_rate = 44_100;
        said.time_base = Some(TimeBase::of(1, 90_000));
        let units = units
            .into_iter()
            .enumerate()
            .map(|(at, mut unit)| {
                unit.set_place(at as i64 * 1536 * 90_000 / 44_100, 0);
                unit
            })
            .collect();
        let has = |name: &str| {
            let found = library().found().expect("found");
            found.encoders.iter().any(|proven| proven.name == name)
        };
        let (name, rate) = if has("libopus") {
            ("libopus", 48_000)
        } else {
            ("aac", 44_100)
        };
        let mut encode = Encode::new(
            name,
            false,
            Asked {
                language: Some("spa".to_string()),
                ..Asked::default()
            },
        );
        let (packets, described) =
            run_part(&mut encode, &said.to_map(), units).expect("encoded");
        let described = PacketDescription::of(&described.expect("described")).expect("packets");
        assert_eq!(described.sample_rate, Some(rate), "{name}");
        assert_eq!(described.language.as_deref(), Some("spa"));
        let last = packets.last().expect("packets");
        let ends = (last.start() + last.length() as i64) as f64
            * f64::from(described.time_base.num)
            / f64::from(described.time_base.den);
        let lasts = 40.0 * 1536.0 / 44_100.0;
        assert!((ends - lasts).abs() < 0.05, "{name}: {ends} s of {lasts}");
    });
}

#[test]
fn surround_whose_sides_are_said_as_such_is_coded_as_the_usual_one_by_aac() {
    cibucan::testing::within(600, || {
        let (described, packets) = encoded("aac", &SIDE, "SL");
        let (sound, units) = decoded(&described, packets);
        assert_eq!(
            speakers_of(&sound),
            Some(BACK.iter().map(ToString::to_string).collect())
        );
        let heard = levels(&sound, &units);
        assert!(heard[4] > 0.2 && heard[5] < 0.05, "{heard:?}");
    });
}

#[test]
fn sound_that_changes_goes_on_in_the_encoder_it_began_with_when_asked() {
    cibucan::testing::within(600, || {
        let (surround, first) = tone(&SIDE, "FC", 30);
        let (stereo, second) = tone(&["FL", "FR"], "FL", 30);
        let mut encode = Encode::new(
            "aac",
            false,
            Asked {
                global_header: true,
                one_sound: true,
                ..Asked::default()
            },
        );
        let mut packets = Vec::new();
        for (described, units, from) in [(surround, first, 0), (stereo, second, 30 * 1536)] {
            encode.described(0, &described).expect("it goes on");
            for mut unit in units {
                unit.set_place(unit.start() + from, 1536);
                assert!(encode.put(0, unit).expect("taken").is_none());
                while let Some(packet) = encode.take(0).expect("given") {
                    packets.push(packet);
                }
            }
        }
        encode.end(0).expect("ended");
        while let Some(packet) = encode.take(0).expect("given") {
            packets.push(packet);
        }
        assert_eq!(encode.changes(0), 0);
        let described = encode.describe(0).expect("described");
        let (sound, units) = decoded(&described, packets);
        let said = SoundDescription::of(&sound).expect("sound");
        assert_eq!(said.channels, 6);
        let seconds = units.iter().map(|unit| unit.parts()[0].len).sum::<u64>() as f64
            / (6.0 * 4.0 * 48_000.0);
        assert!((seconds - 1.92).abs() < 0.08, "{seconds} s");
    });
}

#[test]
fn sound_of_many_channels_keeps_the_clock_of_its_container() {
    cibucan::testing::within(600, || {
        // Matroska counts in thousandths of a second, and not in samples.
        let film = sample::make(
            library(),
            &Sample {
                picture: false,
                sound_encoder: "ac3".into(),
                channels: 6,
                ..Sample::new("audio/x-matroska", 320, 180)
            },
        )
        .expect("made");
        let (described, packets) = tracks_of(&film).remove(0);
        let times: Vec<i64> = packets.iter().map(Unit::start).collect();
        let (_, units) = decoded(&described, packets);
        let decoded: Vec<i64> = units.iter().map(Unit::start).collect();
        assert_eq!(decoded, times);
    });
}
