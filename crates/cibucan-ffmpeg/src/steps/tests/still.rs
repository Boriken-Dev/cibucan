//! `split` to `still.image/jpeg`: which picture of a made film is given, and what is in the JPEG.

use alloc::string::String;
use alloc::vec::Vec;

use cibucan::model::{Limit, compare};
use cibucan::unit::Unit;
use cibucan_media::forms::layout;
use ffmpeg_next::{Packet, codec, format, frame};

use super::super::parts::{Asked, Encode, picture_property};
use super::super::{run_part, test_description};
use super::{h264_encoder, joined, library, open, through, tracks_of};
use crate::raw;

const EDGES: [&str; 4] = ["split", "decode", "filter.picture", "still.image/jpeg"];
/// Pictures a second in what `film` makes.
const RATE: i64 = 25;

/// What a picture of a made film shows.
#[derive(Clone, Copy)]
enum Shows {
    /// One colour: its light.
    Flat(u8),
    /// One colour with noise, as a scan of film has.
    Grain(u8),
    /// Dark, the number of the picture told by its left half.
    Dark,
    /// The right half this much lighter than black.
    Faint(u8),
    /// Two halves of light, the left telling the number of the picture.
    Scene,
}

/// A film of 320 by 240 whose picture `at` shows `shows(at)`, between black bars when `barred`.
fn film(pictures: i64, barred: bool, shows: impl Fn(i64) -> Shows) -> Vec<u8> {
    let mut seed = 7u32;
    let pictures = (0..pictures).map(|at| {
        let mut made = frame::Video::new(format::Pixel::YUV420P, 320, 240);
        for plane in 1..3 {
            made.data_mut(plane).fill(128);
        }
        let stride = made.stride(0);
        for (y, line) in made.data_mut(0).chunks_mut(stride).take(240).enumerate() {
            for (x, sample) in line.iter_mut().take(320).enumerate() {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                *sample = match shows(at) {
                    _ if barred && !(30..210).contains(&y) => 16,
                    Shows::Flat(light) => light,
                    Shows::Grain(light) => light + (seed >> 16) as u8 % 12,
                    Shows::Dark if x < 160 => 20,
                    Shows::Dark => 44,
                    Shows::Faint(_) if x < 160 => 16,
                    Shows::Faint(light) => 16 + light,
                    Shows::Scene if x < 160 => 40 + at as u8,
                    Shows::Scene => 220,
                };
            }
        }
        made.set_pts(Some(at));
        raw::picture_unit(&mut made).expect("a unit")
    });
    let asked = Asked {
        keyframe_ms: 2000,
        bit_rate: Some(4_000_000),
        global_header: true,
        ..Asked::default()
    };
    let mut encode = Encode::new(&h264_encoder(), true, asked);
    let units: Vec<Unit> = pictures.collect();
    let (packets, said) =
        run_part(&mut encode, &test_description(320, 240), units).expect("encoded");
    joined("video/x-matroska", &said.expect("described"), packets).expect("joined")
}

/// The still `after_ms` into `film`, looked for as long as `look_ms`: its light left and right, and its size.
fn still(film: &[u8], after_ms: u64, look_ms: Option<u64>) -> (u8, u8, (u32, u32)) {
    let jpeg = made(film, after_ms, look_ms, 160).expect("a still");
    let picture = read(&jpeg);
    let light = |x: usize| picture.data(0)[60 * picture.stride(0) + x];
    (light(40), light(120), (picture.width(), picture.height()))
}

fn made(film: &[u8], after_ms: u64, look_ms: Option<u64>, width: u32) -> Result<Vec<u8>, String> {
    let mut open = open(
        &EDGES,
        alloc::vec![
            Limit::new(picture_property::WIDTH, compare::AT_MOST, width),
            Limit::exactly(picture_property::LAYOUT, layout::YUV420P),
        ],
    );
    open.options.set("after_ms", after_ms);
    if let Some(look_ms) = look_ms {
        open.options.set("look_ms", look_ms);
    }
    through(&open, film).map(|kept| {
        assert_eq!(kept.units, 1, "one picture");
        kept.bytes
    })
}

fn read(jpeg: &[u8]) -> frame::Video {
    assert_eq!(jpeg.get(..3), Some(&[0xFF, 0xD8, 0xFF][..]), "a JPEG");
    let codec = codec::decoder::find(codec::Id::MJPEG).expect("a decoder of JPEG");
    let mut decoder = codec::context::Context::new_with_codec(codec)
        .decoder()
        .video()
        .expect("opened");
    decoder.send_packet(&Packet::copy(jpeg)).expect("taken");
    decoder.send_eof().expect("ended");
    let mut picture = frame::Video::empty();
    decoder.receive_frame(&mut picture).expect("a picture");
    picture
}

/// The light of the left half of picture `at` of a scene, as a picture of full range has it.
fn left(at: i64) -> u8 {
    ((40 + at - 16) * 255 / 219) as u8
}

#[track_caller]
fn near(have: u8, wanted: u8) {
    assert!(have.abs_diff(wanted) <= 3, "{have} is not {wanted}");
}

#[test]
fn the_first_picture_not_blank_is_given() {
    for (what, blank) in [
        ("black", Shows::Flat(16)),
        ("white", Shows::Flat(235)),
        ("grey", Shows::Flat(120)),
        ("black with grain", Shows::Grain(16)),
    ] {
        for barred in [false, true] {
            let film = film(100, barred, |at| if at < 40 { blank } else { Shows::Scene });
            let (dark, light, size) = still(&film, 400, None);
            assert_eq!(size, (160, 120), "{what}");
            near(dark, left(40));
            near(light, 237);
        }
    }
}

#[test]
fn a_picture_is_the_one_at_the_time_asked() {
    let film = film(150, false, |_| Shows::Scene);
    // The second is past a key frame, so pictures before it are decoded and passed over.
    for at in [0, 63, 120] {
        near(still(&film, (at * 1000 / RATE) as u64, None).0, left(at));
    }
    // Past the end, the last one there is.
    near(still(&film, 60_000, None).0, left(149));
}

#[test]
fn a_dark_scene_is_not_blank() {
    let film = film(
        80,
        false,
        |at| if at < 40 { Shows::Dark } else { Shows::Scene },
    );
    near(still(&film, 0, None).0, ((20 - 16) * 255 / 219) as u8);
}

#[test]
fn a_fade_in_is_followed_until_it_is_clear() {
    // Black, then two grey levels lighter with each picture.
    let film = film(100, false, |at| {
        Shows::Faint((2 * (at - 20)).clamp(0, 150) as u8)
    });
    let (dark, light, _) = still(&film, 0, None);
    near(dark, 0);
    assert!((68..=84).contains(&light), "{light}");
    // Where the chapter ends in the middle of it, the clearest by then.
    let (_, light, _) = still(&film, 0, Some(1400));
    assert!((30..=40).contains(&light), "{light}");
}

#[test]
fn with_blank_pictures_alone_the_first_is_given() {
    let film = film(100, false, |at| match at {
        ..20 => Shows::Scene,
        20..70 => Shows::Flat(60),
        _ => Shows::Scene,
    });
    let blank = ((60 - 16) * 255 / 219) as u8;
    // Looked for no further than a chapter of 1 s, which is blank to its end.
    let (dark, light, _) = still(&film, 1000, Some(1000));
    near(dark, blank);
    near(light, blank);
    // Looked for further, it is the scene after.
    near(still(&film, 1000, None).0, left(70));
    // The film ends while it is looked for.
    near(still(&film_of_one(60), 0, None).0, blank);
}

fn film_of_one(light: u8) -> Vec<u8> {
    film(30, false, |_| Shows::Flat(light))
}

#[test]
fn a_still_is_asked_in_words_it_knows() {
    let film = film_of_one(60);
    let mut wrong = open(&EDGES, alloc::vec![Limit::exactly("layout", "yuv420p")]);
    wrong.options.set("after_ms", "soon");
    let why = through(&wrong, &film).err().expect("refused");
    assert!(why.contains("`after_ms`"), "{why}");
    let rgb = open(&EDGES, alloc::vec![Limit::exactly("layout", "rgb24")]);
    let why = through(&rgb, &film).err().expect("refused");
    assert!(why.contains("yuv420p"), "{why}");
}

#[test]
fn pixels_that_are_not_square_are_made_so() {
    use super::sample::{self, Sample};
    let film = sample::make(
        library(),
        &Sample {
            pixel_aspect: Some((16, 11)),
            pictures: 25,
            ..Sample::new("video/x-matroska", 360, 288)
        },
    )
    .expect("a film");
    assert!(!tracks_of(&film).is_empty());
    let picture = read(&made(&film, 0, None, 1920).expect("a still"));
    assert_eq!((picture.width(), picture.height()), (522, 288));
}
