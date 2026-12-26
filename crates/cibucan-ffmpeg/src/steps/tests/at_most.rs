//! A limit of at most does nothing when the source is under it; one of exactly makes its value whatever the source.

use alloc::vec::Vec;

use cibucan::model::{Limit, compare};
use cibucan::unit::Unit;
use cibucan_media::forms::{PictureDescription, SoundDescription};

use super::super::colour::Colour;
use super::super::parts::{Decode, Filter, Part, picture_graph, sound_graph};
use super::super::sample::{self, Sample};
use super::{library, put_said, tracks_of};

fn most(property: &str, value: u64) -> Vec<Limit> {
    alloc::vec![Limit::new(property, compare::AT_MOST, value)]
}

fn exactly(property: &str, value: u64) -> Vec<Limit> {
    alloc::vec![Limit::new(property, compare::EXACTLY, value)]
}

#[test]
fn a_picture_is_lowered_by_at_most_and_made_by_exactly() {
    let rate = Some(24_000);
    // Rate.
    assert_eq!(
        picture_graph(&most("frame_rate", 60_000), 640, 360, rate, None, 0, None),
        "null"
    );
    assert_eq!(
        picture_graph(&most("frame_rate", 12_000), 640, 360, rate, None, 0, None),
        "fps=12000/1000"
    );
    assert_eq!(
        picture_graph(
            &exactly("frame_rate", 60_000),
            640,
            360,
            rate,
            None,
            0,
            None
        ),
        "fps=60000/1000"
    );
    // A source that does not say its rate is left as it is under at most.
    assert_eq!(
        picture_graph(&most("frame_rate", 12_000), 640, 360, None, None, 0, None),
        "null"
    );
    // Size.
    assert_eq!(
        picture_graph(&most("width", 1280), 640, 360, rate, None, 0, None),
        "null"
    );
    assert!(
        picture_graph(&most("width", 320), 640, 360, rate, None, 0, None)
            .starts_with("scale=320:360")
    );
    assert_eq!(
        picture_graph(&most("height", 720), 640, 360, rate, None, 0, None),
        "null"
    );
    assert!(
        picture_graph(&most("height", 180), 640, 360, rate, None, 0, None)
            .starts_with("scale=640:180")
    );
    assert_eq!(
        picture_graph(&exactly("width", 1280), 640, 360, rate, None, 0, None),
        "scale=1280:-2"
    );
}

#[test]
fn sound_is_lowered_by_at_most_and_made_by_exactly() {
    // Rate.
    assert_eq!(
        sound_graph(&most("sample_rate", 48_000), 44_100, 2),
        "anull"
    );
    assert_eq!(
        sound_graph(&most("sample_rate", 32_000), 44_100, 2),
        "aresample=32000"
    );
    assert_eq!(
        sound_graph(&exactly("sample_rate", 48_000), 44_100, 2),
        "aresample=48000"
    );
    // Channels.
    assert_eq!(sound_graph(&most("channels", 6), 48_000, 2), "anull");
    assert_eq!(
        sound_graph(&most("channels", 2), 48_000, 6),
        "aformat=channel_layouts=stereo"
    );
    assert_eq!(
        sound_graph(&exactly("channels", 6), 48_000, 2),
        "aformat=channel_layouts=5.1"
    );
}

/// The sample's tracks decoded: its pictures and its sound, each with its description.
fn decoded() -> Vec<(Vec<Unit>, cibucan::guatiao::Map)> {
    let made = sample::make(library(), &Sample::new("video/mp4", 320, 240)).expect("a sample");
    tracks_of(&made)
        .into_iter()
        .map(|(described, packets)| {
            let mut decode = Decode::new(None);
            decode.described(0, &described).expect("described");
            let (frames, said) = put_said(&mut decode, packets).expect("decoded");
            (frames, said[0].1.clone())
        })
        .collect()
}

#[test]
fn a_filter_under_a_limit_of_at_most_gives_its_source_as_it_is() {
    use cibucan::guatiao::{FromValue, Value};
    cibucan::testing::within(600, || {
        let mut tracks = decoded().into_iter();
        let (pictures, described) = tracks.next().expect("pictures");
        let count = pictures.len();
        let mut filter = Filter::new(
            true,
            alloc::vec![Limit::new("frame_rate", compare::AT_MOST, 60_000_u64)],
            Colour::default(),
        );
        filter.described(0, &described).expect("described");
        let (out, said) = put_said(&mut filter, pictures).expect("filtered");
        assert_eq!(
            out.len(),
            count,
            "25 pictures a second stay 25 under at most 60"
        );
        let picture = PictureDescription::of(&said[0].1).expect("pictures");
        let source = PictureDescription::of(&described).and_then(|picture| picture.frame_rate);
        assert!(source.is_some_and(|rate| rate < 60_000), "{source:?}");
        assert_eq!(
            picture.frame_rate, source,
            "the source's rate, not the limit"
        );

        let (sound, described) = tracks.next().expect("sound");
        let mut filter = Filter::new(
            false,
            alloc::vec![
                Limit::new("sample_rate", compare::AT_MOST, 96_000_u64),
                Limit::new("channels", compare::AT_MOST, 6_u64),
            ],
            Colour::default(),
        );
        filter.described(0, &described).expect("described");
        let (_, said) = put_said(&mut filter, sound).expect("filtered");
        let sound = SoundDescription::from_value(&Value::from(said[0].1.clone())).expect("sound");
        assert_eq!((sound.sample_rate, sound.channels), (48_000, 2));
    });
}

#[test]
fn a_pictures_sides_are_made_whole_multiples_where_an_encoder_takes_no_other() {
    let most = |high: u64| [Limit::at_most("height", high)];
    let graph =
        |holds: &[Limit], width, height, of| picture_graph(holds, width, height, None, None, 0, of);
    assert_eq!(graph(&[], 853, 480, None), "null");
    assert_eq!(graph(&[], 853, 480, Some(2)), "crop=w=852:h=480");
    assert_eq!(graph(&[], 1920, 1080, Some(2)), "null");
    assert_eq!(graph(&[], 1920, 1080, Some(16)), "crop=w=1920:h=1072");
    assert_eq!(
        graph(&most(720), 1920, 1080, Some(16)),
        "scale=w=1280:h=720"
    );
    assert_eq!(graph(&most(480), 1920, 1080, Some(16)), "scale=w=848:h=480");
}
