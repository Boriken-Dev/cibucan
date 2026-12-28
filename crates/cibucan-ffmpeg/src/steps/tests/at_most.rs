//! A limit of at most does nothing when the source is under it; one of exactly makes its value whatever the source.

use alloc::vec::Vec;

use cibucan::model::{Limit, compare};
use cibucan::unit::Unit;
use cibucan_media::forms::{PacketDescription, PictureDescription, SoundDescription};

use super::super::colour::Colour;
use super::super::parts::{Decode, Encode, Filter, Part, picture_graph, sound_graph};
use super::super::sample::{self, Sample};
use super::{asked, h264_encoder, library, put_said, tracks_of};
use crate::arguments::{Sides, sides};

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
    let (even, sixteens) = (Some(sides("libx264")), Some(sides("h264_mediacodec")));
    assert_eq!(graph(&[], 853, 480, None), "null");
    assert_eq!(graph(&[], 853, 480, even), "crop=w=852:h=480");
    assert_eq!(graph(&[], 1920, 1080, even), "null");
    assert_eq!(graph(&[], 1920, 1080, sixteens), "crop=w=1920:h=1072");
    assert_eq!(
        graph(&most(720), 1920, 1080, sixteens),
        "scale=w=1280:h=720,setsar=sar=sar:max=65535"
    );
    assert_eq!(
        graph(&most(480), 1920, 1080, sixteens),
        "scale=w=848:h=480,setsar=sar=sar:max=65535"
    );
    let eights = Some(sides("libkvazaar"));
    assert_eq!(
        graph(&[], 854, 480, eights),
        "scale=w=848:h=480,setsar=sar=sar:max=65535"
    );
    assert_eq!(
        graph(&most(240), 854, 480, eights),
        "scale=w=424:h=240,setsar=sar=sar:max=65535"
    );
    assert_eq!(
        graph(&most(240), 854, 480, even),
        "scale=854:240:force_original_aspect_ratio=decrease:force_divisible_by=2"
    );
    // Pixels that are not square are fitted as shown, and only an encoder of even sides is told they are square.
    let wide = |of| picture_graph(&most(240), 720, 480, None, Some((8, 9)), 0, of);
    assert_eq!(wide(even), "scale=320:240,setsar=1");
    assert_eq!(wide(eights), "scale=320:240,setsar=sar=sar:max=65535");
}

/// The width, the height and the shape of a pixel of what `encode` makes of twenty pictures of 854 by 480, brought
/// within `most_high` lines first where one is said.
fn made_of_854_by_480(
    mut encode: Encode,
    filter: Option<Filter>,
    name: &str,
) -> (Option<u32>, Option<u32>, Option<(u32, u32)>) {
    let mut description = super::super::test_description(854, 480);
    let mut pictures: Vec<Unit> = (0..20)
        .filter_map(|at| super::super::test_picture(854, 480, at))
        .collect();
    if let Some(mut filter) = filter {
        filter.described(0, &description).expect("described");
        let (filtered, said) = put_said(&mut filter, pictures).expect("filtered");
        (pictures, description) = (filtered, said[0].1.clone());
    }
    let (packets, described) = super::super::run_part(&mut encode, &description, pictures)
        .unwrap_or_else(|why| panic!("{name}: {why}"));
    assert!(!packets.is_empty(), "{name}");
    let described = PacketDescription::of(&described.expect("described")).expect("packets");
    let shape = described
        .pixel_aspect
        .map(|shape| (shape.width, shape.height));
    (described.width, described.height, shape)
}

fn within(most_high: u64, sides: Sides) -> Filter {
    let holds = alloc::vec![Limit::at_most("height", most_high)];
    Filter::new(true, holds, Colour::default()).in_multiples(sides)
}

#[test]
fn an_encoder_fits_the_pictures_it_alone_knows_to_fit() {
    cibucan::testing::within(600, || {
        // The sides of an encoder that takes only multiples of eight, asked of the one this build has.
        let eights = sides("libkvazaar");
        let name = h264_encoder();
        let encode = || Encode::new(&name, true, asked(0, true)).asking(eights);
        let kept = Some((427, 424));
        assert_eq!(
            made_of_854_by_480(encode(), None, "unscaled"),
            (Some(848), Some(480), kept)
        );
        // Scaled by a filter that knew of even sides alone.
        let filter = within(240, sides("libx264"));
        let (width, height, _) = made_of_854_by_480(encode(), Some(filter), "scaled twice");
        assert_eq!((width, height), (Some(424), Some(240)));
        // Scaled once, by a filter that knew.
        let filter = within(240, eights);
        assert_eq!(
            made_of_854_by_480(encode(), Some(filter), "scaled"),
            (Some(424), Some(240), kept)
        );
    });
}

#[test]
fn libkvazaar_takes_a_picture_of_854_by_480_scaled_and_not() {
    cibucan::testing::within(600, || {
        if !crate::library::encodes("libkvazaar") {
            eprintln!("not run: there is no libkvazaar here");
            return;
        }
        let encode = || Encode::new("libkvazaar", true, asked(0, true));
        let (width, height, _) = made_of_854_by_480(encode(), None, "unscaled");
        assert_eq!((width, height), (Some(848), Some(480)));
        let filter = within(240, sides("libkvazaar"));
        let (width, height, _) = made_of_854_by_480(encode(), Some(filter), "scaled");
        assert_eq!((width, height), (Some(424), Some(240)));
    });
}
