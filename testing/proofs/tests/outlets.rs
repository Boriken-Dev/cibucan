//! Each outlet as a host has it: loaded from its plugin library, lent a listing of the host's own, and answering
//! through the kind.

extern crate alloc;

use alloc::collections::BTreeMap;

use cibucan::error;
use cibucan::guatiao::Map;
use cibucan::guatiao::library::ProviderError;
use cibucan::outlet::{Answer, Asked, Item, Listing, Outlet, Piece, Pieces, Rendition};
use cibucan_media::facts;
use cibucan_proofs::{load, outlet};

#[derive(Clone)]
struct Lent {
    item: Item,
    pieces: BTreeMap<String, Pieces>,
}

impl Listing for Lent {
    fn item(&mut self) -> Result<Item, ProviderError> {
        Ok(self.item.clone())
    }

    fn pieces(&mut self, rendition: &str) -> Result<Pieces, ProviderError> {
        self.pieces
            .get(rendition)
            .cloned()
            .ok_or_else(|| error::not_found("no such rendition"))
    }
}

/// An item of one rendition, `live` or whole, of two pieces.
fn lent(live: bool) -> Lent {
    let mut facts = Map::new();
    facts.set(facts::BIT_RATE, 1000u64);
    let rendition = Rendition {
        id: "main".to_string(),
        format: "video/mp4;codecs=\"avc1.42C01E\"".to_string(),
        facts,
        ..Rendition::default()
    };
    let piece = |number: u64| Piece {
        number,
        start_ms: number * 2000,
        length_ms: 2000,
        ..Piece::default()
    };
    let pieces = Pieces {
        pieces: vec![piece(0), piece(1)],
        even_ms: Some(2000),
        zero_unix_ms: Some(0),
        ..Pieces::default()
    };
    Lent {
        item: Item {
            renditions: vec![rendition],
            live,
            now_unix_ms: live.then_some(5000),
            ..Item::default()
        },
        pieces: BTreeMap::from([("main".to_string(), pieces)]),
    }
}

fn ask(outlet: &dyn Outlet, lent: &Lent, name: &str, query: Option<&str>) -> Answer {
    let asked = Asked {
        name: name.to_string(),
        query: query.map(str::to_string),
        options: Map::new(),
    };
    outlet
        .answer(lent.clone().into_object(), asked)
        .expect("an answer")
}

fn piece(number: u64) -> Answer {
    Answer::Piece {
        rendition: "main".to_string(),
        piece: number,
        part: None,
    }
}

#[test]
fn each_outlet_answers_through_its_kind() {
    let registry = load(&["cibucan_hls_plugin", "cibucan_dash_plugin"]);
    let cases = [
        ("cibucan_hls", "index.m3u8", "#EXTM3U", "main/seg-1.m4s"),
        ("cibucan_dash", "manifest.mpd", "<?xml", "main/seg-1.m4s"),
    ];
    for (id, entry, head, segment) in cases {
        let outlet = outlet(&registry, id);
        let info = outlet.describe().expect("described");
        assert_eq!((info.id.as_str(), info.entry.as_str()), (id, entry));
        assert!(info.live && info.whole && info.options.is_none());

        let lent = lent(false);
        match ask(&*outlet, &lent, entry, None) {
            Answer::Text { format, body, .. } => {
                assert_eq!(format, info.format);
                assert!(body.starts_with(head), "{body}");
            }
            other => panic!("not a list: {other:?}"),
        }
        assert_eq!(
            ask(&*outlet, &lent, "main/start.mp4", None),
            Answer::Start {
                rendition: "main".to_string()
            }
        );
        assert_eq!(ask(&*outlet, &lent, segment, None), piece(1));
        assert_eq!(
            ask(&*outlet, &lent, "main/seg-2.m4s", None),
            Answer::Missing
        );
        assert_eq!(
            ask(&*outlet, &lent, "../main/seg-1.m4s", None),
            Answer::Missing
        );

        let mut options = Map::new();
        options.set("window", 1u64);
        let asked = Asked {
            name: entry.to_string(),
            query: None,
            options,
        };
        let refused = outlet
            .answer(lent.clone().into_object(), asked)
            .expect_err("an option it has none of");
        assert!(refused.message().contains("window"), "{refused:?}");
    }
    assert_eq!(
        outlet(&registry, "cibucan_hls")
            .describe()
            .expect("described")
            .also,
        ["application/x-mpegURL", "audio/mpegurl"]
    );
}

#[test]
fn an_answer_that_waits_crosses_too() {
    let registry = load(&["cibucan_hls_plugin", "cibucan_dash_plugin"]);
    let lent = lent(true);
    let later = |part| Answer::Later {
        rendition: "main".to_string(),
        piece: 2,
        part,
    };
    let hls = outlet(&registry, "cibucan_hls");
    assert_eq!(
        ask(&*hls, &lent, "index.m3u8", Some("_HLS_msn=2")),
        later(None)
    );
    let dash = outlet(&registry, "cibucan_dash");
    assert_eq!(ask(&*dash, &lent, "main/seg-2.m4s", None), later(None));
}

#[test]
fn a_hosts_count_of_jumps_crosses_to_the_list() {
    let registry = load(&["cibucan_hls_plugin"]);
    let mut lent = lent(true);
    lent.pieces.get_mut("main").expect("cut").jumps = Some(2);
    let hls = outlet(&registry, "cibucan_hls");
    match ask(&*hls, &lent, "index.m3u8", None) {
        Answer::Text { body, .. } => {
            assert!(body.contains("#EXT-X-DISCONTINUITY-SEQUENCE:2\n"), "{body}")
        }
        other => panic!("not a list: {other:?}"),
    }
}
