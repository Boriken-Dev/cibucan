use std::io::Cursor;

use cibucan::guatiao::Map;
use cibucan::model::{Described, Limit};
use cibucan::plan::{Request, Want, plan};
use cibucan::unit::{Slots, unit_of_vec};
use cibucan::{BYTES, RunHandle, Step};
use cibucan_media::forms::{PICTURE, PictureDescription};
use image::{ImageFormat, Rgba, RgbaImage};

use super::*;

fn png(width: u32, height: u32) -> Vec<u8> {
    let picture = RgbaImage::from_fn(width, height, |x, y| {
        Rgba([(x % 256) as u8, (y % 256) as u8, 128, 255])
    });
    let mut out = Cursor::new(Vec::new());
    picture
        .write_to(&mut out, ImageFormat::Png)
        .expect("written");
    out.into_inner()
}

fn png_flow() -> Described {
    Described::new(BYTES).with(cibucan::model::bytes::TYPE, "image/png")
}

/// Runs `edges` of the step over `input` in one stage, as the planner would hand them.
fn run(
    step: &PicturesStep,
    edges: &[&str],
    input: Described,
    holds: Vec<Limit>,
    bytes: Vec<u8>,
) -> (Map, Vec<u8>) {
    let open = Open {
        edges: edges.iter().map(|name| name.to_string()).collect(),
        inputs: vec![input],
        holds: vec![holds],
        ..Open::default()
    };
    let mut run = RunHandle::new(step.open(open, cibucan::flow::no_signal()).expect("opens"));
    let mut slots = Slots::new(4);
    slots.put(unit_of_vec(bytes)).expect("room");
    run.offer(0, &mut slots).expect("taken");
    run.end(0).expect("ended");
    let mut out = Slots::new(4);
    let moved = run.pull(0, &mut out).expect("pulled");
    assert_eq!(moved.count, 1);
    assert!(moved.ended);
    let unit = out.take().expect("a unit");
    (
        run.describe(0).expect("described"),
        unit.bytes(0).expect("memory").to_vec(),
    )
}

#[test]
fn a_png_is_read_held_to_a_size_and_written_as_a_jpeg_in_one_stage() {
    cibucan::testing::within(120, || {
        let step = PicturesStep::default();
        let wanted = Want::of(BYTES)
            .holding(Limit::exactly(cibucan::model::bytes::TYPE, "image/jpeg"))
            .holding(Limit::at_most("width", 40));
        let found = plan(&Request {
            have: vec![png_flow()],
            want: vec![wanted],
            steps: vec![step.edges().expect("edges")],
            ..Request::default()
        })
        .expect("a way");
        assert_eq!(found.stages.len(), 1, "joined: {:?}", found.stages);
        let stage = &found.stages[0];
        assert!(stage.joined);
        assert_eq!(stage.edges, vec!["decode", "scale", "encode_jpeg"]);

        // The limits the planner asked of the stage reach the edge that obeys them.
        let (described, bytes) = run(
            &step,
            &["decode", "scale", "encode_jpeg"],
            png_flow(),
            stage.holds[0].clone(),
            png(100, 50),
        );
        assert_eq!(&bytes[..2], &[0xFF, 0xD8], "a JPEG");
        let written = image::load_from_memory(&bytes).expect("reads back");
        assert_eq!((written.width(), written.height()), (40, 20));
        assert!(Limit::exactly(cibucan::model::bytes::TYPE, "image/jpeg").holds(&described));
    });
}

#[test]
fn a_picture_is_one_unit_described_once() {
    let step = PicturesStep::default();
    let (described, pixels) = run(&step, &["decode"], png_flow(), Vec::new(), png(3, 2));
    let picture = PictureDescription::of(&described).expect("a picture");
    assert_eq!((picture.width, picture.height), (3, 2));
    assert_eq!(pixels.len(), 3 * 2 * 4);
}

#[test]
fn a_picture_is_scaled_to_fit_and_keeps_its_shape() {
    let step = PicturesStep::default();
    let (described, pixels) = run(&step, &["decode"], png_flow(), Vec::new(), png(100, 50));
    let input = Described {
        form: PICTURE.to_string(),
        description: described,
    };
    let (scaled, _) = run(
        &step,
        &["scale"],
        input,
        vec![Limit::at_most("width", 10)],
        pixels,
    );
    let picture = PictureDescription::of(&scaled).expect("a picture");
    assert_eq!((picture.width, picture.height), (10, 5));
}

#[test]
fn a_picture_larger_than_allowed_is_refused_before_its_pixels_are_made() {
    let step = PicturesStep::new(PicturesConfig {
        max_pixels: 100,
        quality: 85,
    });
    let open = Open {
        edges: vec!["decode".to_string()],
        inputs: vec![png_flow()],
        ..Open::default()
    };
    let mut run = RunHandle::new(step.open(open, cibucan::flow::no_signal()).expect("opens"));
    let mut slots = Slots::new(1);
    slots.put(unit_of_vec(png(20, 20))).expect("room");
    run.offer(0, &mut slots).expect("taken");
    let refused = run.end(0).expect_err("too large");
    assert!(refused.message().contains("more pixels"), "{refused:?}");
}

#[test]
fn it_passes_the_contract_suite() {
    cibucan::testing::within(120, || {
        let step = PicturesStep::default();
        let open = Open {
            edges: vec!["decode".to_string()],
            inputs: vec![png_flow()],
            ..Open::default()
        };
        cibucan::testing::suite(&step, &open, &|| vec![unit_of_vec(png(2, 2))]).expect("passes");
    });
}
