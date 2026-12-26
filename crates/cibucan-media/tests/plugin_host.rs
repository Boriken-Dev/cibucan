//! A host that has an engine's edges alone, as of a loaded plugin, plans with them and opens what it chose.

use cibucan_media::edges::{abilities_of, edges_of, open_of, spec_of};
use cibucan_media::limits::{self, Limits, property};
use cibucan_media::models::{Abilities, Media};
use cibucan_media::testing::mocks::MockStreams;
use cibucan_media::{ByteConverter, Spec, StreamSpec, plan};

fn known() -> Abilities {
    MockStreams.abilities().expect("abilities")
}

#[test]
fn an_engines_abilities_are_read_back_from_its_edges() {
    let known = known();
    let mut edges = edges_of(&known, &[]);
    let mut other = edges.edges[0].clone();
    other.name = "decode".to_string();
    edges.edges.push(other);
    let read = abilities_of(&edges);
    assert_eq!(read.engine, known.engine);
    assert_eq!(read.abilities.len(), known.abilities.len());
    for (read, known) in read.abilities.iter().zip(&known.abilities) {
        assert_eq!((&read.from, &read.to), (&known.from, &known.to));
        assert_eq!(read.lossless, known.lossless);
        assert_eq!(read.cost.cpu, known.cost.cpu);
        assert!(
            known.limits.iter().all(|name| read.limits.contains(name)),
            "{:?} of {:?}",
            read.limits,
            known.limits
        );
    }

    edges.edges.remove(0);
    let read = abilities_of(&edges);
    assert_eq!(
        read.abilities[0].from, "",
        "a place with no edge takes nothing"
    );
    assert_eq!(read.abilities[1].to, known.abilities[1].to);
}

#[test]
fn a_way_planned_from_edges_is_opened_as_it_was_planned() {
    let known = known();
    let read = abilities_of(&edges_of(&known, &[]));
    let ways = plan::plan(&plan::Request {
        input: Media {
            format: "video/x-matroska; codecs=\"avc1, ac-3\"".to_string(),
            properties: Limits::new()
                .with(property::WIDTH, 1920)
                .with(property::HEIGHT, 1080),
        },
        accepts: vec![plan::Accept {
            format: "video/mp2t; codecs=\"avc1, mp4a.40.2\"".to_string(),
            limits: Limits::new().with(limits::MAX_HEIGHT, 720),
        }],
        limits: Limits::new(),
        engines: vec![read],
    })
    .expect("planned");
    let way = plan::first_conversion(&ways).expect("a conversion");
    let mut spec = way.spec.clone().expect("a spec");
    spec.device = Some("mock:0".to_string());
    spec.stream = Some(StreamSpec {
        keep_clock: Some(true),
        sound_track: Some(2),
        ..spec.stream.unwrap_or_default()
    });
    let open = open_of(way.ability.expect("an ability") as usize, &spec);
    assert_eq!(spec_of(&open, &known).expect("a spec"), spec);
}

#[test]
fn a_format_the_edge_does_not_make_is_refused() {
    let spec = Spec {
        from: "video/mp4".to_string(),
        to: "video/mp2t; codecs=\"hvc1\"".to_string(),
        ..Spec::default()
    };
    let why = spec_of(&open_of(1, &spec), &known()).expect_err("refused");
    assert!(why.contains("hvc1"), "{why}");
}

#[test]
fn sound_no_browser_has_is_converted_and_its_picture_handed_on() {
    for (picture, sound) in [("avc1", "dtsc"), ("avc1", "mlpa"), ("avc1", "pcm")] {
        let ways = plan::plan(&plan::Request {
            input: Media {
                format: format!("video/x-matroska; codecs=\"{picture}, {sound}\""),
                properties: Limits::new(),
            },
            accepts: vec![plan::Accept {
                format: "video/mp2t; codecs=\"avc1, mp4a.40.2\"".to_string(),
                limits: Limits::new(),
            }],
            limits: Limits::new(),
            engines: vec![known()],
        })
        .expect("planned");
        let way = plan::first_conversion(&ways).expect("a conversion");
        let changed: Vec<&str> = way
            .changes
            .iter()
            .map(|change| change.what.as_str())
            .collect();
        assert_eq!(changed, ["format", "sound"], "{sound}");
    }
}
