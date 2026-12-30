//! Each rule by the text that comes out, and each name by its answer through the outlet's kind.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use cibucan::error;
use cibucan::guatiao::Map;
use cibucan::guatiao::library::ProviderError;
use cibucan::outlet::{
    Answer, Asked, Item, Listing, Making, Outlet, Part, Piece, Pieces, Rendition, Track,
};
use cibucan_media::facts::{self, kind};
use cibucan_media::outlets::Cuts;

use crate::{DashOutlet, listed, manifest};

/// 2026-01-01T12:00:00Z.
const ZERO: i64 = 1_767_268_800_000;

fn map(numbers: &[(&str, u64)], texts: &[(&str, &str)]) -> Map {
    let mut map = Map::new();
    for (name, value) in numbers {
        map.set(name, *value);
    }
    for (name, value) in texts {
        map.set(name, *value);
    }
    map
}

fn rendition(id: &str, format: &str, peak: u64, tracks: Vec<Track>) -> Rendition {
    Rendition {
        id: id.to_string(),
        format: format.to_string(),
        facts: map(&[(facts::PEAK_BIT_RATE, peak)], &[]),
        tracks,
        ..Rendition::default()
    }
}

fn picture(width: u64, height: u64) -> Track {
    Track {
        kind: kind::PICTURE.to_string(),
        facts: map(
            &[
                (facts::WIDTH, width),
                (facts::HEIGHT, height),
                (facts::FRAME_RATE, 29_970),
            ],
            &[],
        ),
    }
}

fn sound(language: &str) -> Track {
    let texts: &[(&str, &str)] = if language.is_empty() {
        &[]
    } else {
        &[(facts::LANGUAGE, language)]
    };
    Track {
        kind: kind::SOUND.to_string(),
        facts: map(&[(facts::CHANNELS, 2), (facts::SAMPLE_RATE, 48_000)], texts),
    }
}

/// Pictures alone.
fn video(id: &str, width: u64, height: u64, peak: u64) -> Rendition {
    rendition(
        id,
        "video/mp4;codecs=\"avc1.64001f\"",
        peak,
        vec![picture(width, height)],
    )
}

/// Pictures with sound in one.
fn muxed(id: &str, width: u64, height: u64, peak: u64) -> Rendition {
    rendition(
        id,
        "video/mp4;codecs=\"avc1.64001f,mp4a.40.2\"",
        peak,
        vec![picture(width, height), sound("")],
    )
}

/// Pictures alone, two languages of sound apart, and a text.
fn apart() -> Item {
    let mut video = rendition(
        "v",
        "video/mp4;codecs=\"avc1.64001f\"",
        3_000_000,
        vec![picture(1280, 720)],
    );
    video.beside = vec!["en".to_string(), "es".to_string(), "cc".to_string()];
    let audio = "audio/mp4;codecs=\"mp4a.40.2\"";
    let text = Track {
        kind: kind::TEXT.to_string(),
        facts: map(
            &[],
            &[(facts::LANGUAGE, "en"), (facts::TITLE, "A <b> & \"c\"")],
        ),
    };
    item(vec![
        video,
        rendition("en", audio, 128_000, vec![sound("en")]),
        rendition("es", audio, 96_000, vec![sound("es")]),
        rendition("cc", "text/vtt", 1000, vec![text]),
    ])
}

/// The host's word that every piece is read whole from its own beginning.
fn whole_start(mut rendition: Rendition) -> Rendition {
    rendition.facts.set(facts::WHOLE_START, true);
    rendition
}

/// Pieces of these lengths, one after another from the item's 0.
fn pieces(lengths: &[u64]) -> Pieces {
    let mut start = 0;
    let pieces = lengths
        .iter()
        .zip(0..)
        .map(|(length, number)| {
            let piece = Piece {
                number,
                start_ms: start,
                length_ms: *length,
                ..Piece::default()
            };
            start += length;
            piece
        })
        .collect();
    Pieces {
        pieces,
        ..Pieces::default()
    }
}

/// `count` live pieces of 4 s, the first numbered `first` and beginning at `first` times 4 s.
fn window(first: u64, count: u64, even: bool) -> Pieces {
    let pieces = (first..first + count)
        .map(|number| Piece {
            number,
            start_ms: number * 4000,
            length_ms: 4000,
            ..Piece::default()
        })
        .collect();
    Pieces {
        pieces,
        even_ms: even.then_some(4000),
        zero_unix_ms: Some(ZERO),
        ..Pieces::default()
    }
}

/// The same with parts of 1 s, and the piece after them being made.
fn parted(first: u64, count: u64, even: bool) -> Pieces {
    let mut cut = window(first, count, even);
    let part = |at| Part {
        length_ms: 1000,
        begins: at == 0,
    };
    for piece in &mut cut.pieces {
        piece.parts = (0..4).map(part).collect();
    }
    cut.making = Some(Making {
        number: first + count,
        start_ms: (first + count) * 4000,
        parts: (0..2).map(part).collect(),
        ..Making::default()
    });
    cut.part_ms = Some(1000);
    cut
}

fn item(renditions: Vec<Rendition>) -> Item {
    Item {
        renditions,
        ..Item::default()
    }
}

fn live(renditions: Vec<Rendition>) -> Item {
    Item {
        live: true,
        now_unix_ms: Some(ZERO as u64 + 60_000),
        clock: Some("/now?a=1&b=2".to_string()),
        ..item(renditions)
    }
}

fn all(item: &Item, cut: &Pieces) -> Cuts {
    listed(item)
        .iter()
        .map(|r| (r.id.clone(), cut.clone()))
        .collect()
}

struct Lent {
    item: Item,
    cuts: Cuts,
}

impl Listing for Lent {
    fn item(&mut self) -> Result<Item, ProviderError> {
        Ok(self.item.clone())
    }

    fn pieces(&mut self, rendition: &str) -> Result<Pieces, ProviderError> {
        self.cuts
            .get(rendition)
            .cloned()
            .ok_or_else(|| error::not_found("no such rendition"))
    }
}

fn ask(item: &Item, cuts: &Cuts, name: &str) -> Answer {
    let lent = Lent {
        item: item.clone(),
        cuts: cuts.clone(),
    };
    let asked = Asked {
        name: name.to_string(),
        ..Asked::default()
    };
    DashOutlet
        .answer(lent.into_object(), asked)
        .expect("an answer")
}

fn text(item: &Item, cuts: &Cuts) -> String {
    match ask(item, cuts, "manifest.mpd") {
        Answer::Text {
            format,
            body,
            keep_ms,
        } => {
            assert_eq!(format, "application/dash+xml");
            assert_eq!(keep_ms, 0);
            assert_eq!(body, manifest(item, cuts).expect("a manifest"));
            balanced(&body);
            body
        }
        other => panic!("not a manifest: {other:?}"),
    }
}

/// Every element opened is closed, in order, and no attribute holds a bare `<` or `"`.
fn balanced(xml: &str) {
    let mut open: Vec<&str> = Vec::new();
    for tag in xml.split('<').skip(1) {
        let (tag, _) = tag.split_once('>').expect("a tag ends");
        if tag.starts_with('?') {
            continue;
        }
        assert_eq!(tag.matches('"').count() % 2, 0, "{tag}");
        if let Some(name) = tag.strip_prefix('/') {
            assert_eq!(open.pop(), Some(name), "{xml}");
        } else if !tag.ends_with('/') {
            open.push(tag.split_whitespace().next().expect("a name"));
        }
    }
    assert!(open.is_empty(), "{open:?} left open:\n{xml}");
}

#[track_caller]
fn assert_has(text: &str, what: &str) {
    assert!(text.contains(what), "no {what:?} in:\n{text}");
}

#[test]
fn a_whole_item_is_a_static_manifest_with_every_piece_as_given() {
    let item = item(vec![whole_start(video("main", 1280, 720, 4_000_000))]);
    let cuts = all(&item, &pieces(&[4000, 2500, 6006]));
    assert_eq!(
        text(&item, &cuts),
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" profiles=\"urn:mpeg:dash:profile:isoff-live:2011\" type=\"static\" \
mediaPresentationDuration=\"PT12.506S\" minBufferTime=\"PT8S\">
  <Period id=\"p0\" start=\"PT0S\">
    <AdaptationSet id=\"0\" contentType=\"video\" mimeType=\"video/mp4\" segmentAlignment=\"true\" startWithSAP=\"1\">
      <Representation id=\"main\" bandwidth=\"4000000\" codecs=\"avc1.64001f\" width=\"1280\" \
height=\"720\" frameRate=\"2997/100\">
        <SegmentTemplate timescale=\"1000\" media=\"$RepresentationID$/seg-$Number$.m4s\" \
initialization=\"$RepresentationID$/start.mp4\" startNumber=\"0\">
          <SegmentTimeline>
            <S t=\"0\" d=\"4000\"/>
            <S t=\"4000\" d=\"2500\"/>
            <S t=\"6500\" d=\"6006\"/>
          </SegmentTimeline>
        </SegmentTemplate>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>
"
    );
    assert_eq!(
        ask(&item, &cuts, "main/start.mp4"),
        Answer::Start {
            rendition: "main".to_string()
        }
    );
    assert_eq!(
        ask(&item, &cuts, "main/seg-2.m4s"),
        Answer::Piece {
            rendition: "main".to_string(),
            piece: 2,
            part: None
        }
    );
    assert_eq!(ask(&item, &cuts, "main/seg-3.m4s"), Answer::Missing);
}

#[test]
fn the_length_said_is_the_items_and_a_jump_begins_another_period() {
    let mut one = item(vec![video("main", 1280, 720, 9)]);
    one.length_ms = Some(9000);
    let mpd = text(&one, &all(&one, &pieces(&[4000, 4000])));
    assert_has(&mpd, "mediaPresentationDuration=\"PT9S\"");

    let mut cut = pieces(&[4000, 4000, 3000]);
    cut.pieces[2].start_ms = 100;
    cut.pieces[2].jumped = true;
    let mpd = text(&one, &all(&one, &cut));
    assert_has(&mpd, "mediaPresentationDuration=\"PT11S\"");
    assert_has(&mpd, "<Period id=\"p0\" start=\"PT0S\" duration=\"PT8S\">");
    assert_has(&mpd, "<Period id=\"p1\" start=\"PT8S\" duration=\"PT3S\">");
    assert_has(&mpd, "presentationTimeOffset=\"100\" startNumber=\"2\">");
}

#[test]
fn sound_and_text_beside_the_pictures_are_sets_of_their_own() {
    let item = apart();
    let cuts = all(&item, &pieces(&[4000]));
    let mpd = text(&item, &cuts);
    assert_has(
        &mpd,
        "<AdaptationSet id=\"0\" contentType=\"video\" mimeType=\"video/mp4\"",
    );
    assert_has(
        &mpd,
        "<AdaptationSet id=\"1\" contentType=\"audio\" mimeType=\"audio/mp4\" lang=\"en\"",
    );
    assert_has(
        &mpd,
        "<AdaptationSet id=\"2\" contentType=\"audio\" mimeType=\"audio/mp4\" lang=\"es\"",
    );
    assert_has(
        &mpd,
        "<AdaptationSet id=\"3\" contentType=\"text\" mimeType=\"text/vtt\" lang=\"en\"",
    );
    assert_has(&mpd, "<Label>A &lt;b&gt; &amp; &quot;c&quot;</Label>");
    assert_has(&mpd, "value=\"subtitle\"");
    assert_eq!(mpd.matches("value=\"main\"").count(), 1, "{mpd}");
    assert_has(&mpd, "audioSamplingRate=\"48000\"");
    assert_has(&mpd, "audio_channel_configuration:2011\" value=\"2\"/>");
    // WebVTT has no start.
    let cc = &mpd[mpd.find("id=\"cc\"").expect("the text")..];
    assert_has(cc, "seg-$Number$.vtt");
    assert!(!cc.contains("initialization"), "{cc}");
    assert_eq!(ask(&item, &cuts, "cc/start.mp4"), Answer::Missing);
    assert!(matches!(
        ask(&item, &cuts, "es/start.mp4"),
        Answer::Start { .. }
    ));
}

#[test]
fn renditions_of_one_set_are_said_to_be_aligned_only_where_they_are() {
    let item = item(vec![video("hd", 1280, 720, 9), video("sd", 640, 360, 1)]);
    let mut cuts = all(&item, &pieces(&[4000, 4000]));
    let mpd = text(&item, &cuts);
    assert_eq!(mpd.matches("<AdaptationSet").count(), 1, "{mpd}");
    assert_has(&mpd, "segmentAlignment=\"true\"");
    assert_has(&mpd, "<Representation id=\"sd\" bandwidth=\"1\"");

    cuts.insert("sd".to_string(), pieces(&[5000, 3000]));
    assert!(!text(&item, &cuts).contains("segmentAlignment"));
}

#[test]
fn a_rendition_of_pictures_and_sound_in_one_is_left_out() {
    let mut item = apart();
    // The one to begin with, with a sound beside it that nothing else names.
    let mut whole = muxed("whole", 640, 360, 500_000);
    whole.beside = vec!["fr".to_string()];
    item.renditions.insert(0, whole);
    item.renditions
        .push(rendition("fr", "audio/mp4", 1000, vec![sound("fr")]));
    let names: Vec<&str> = listed(&item).iter().map(|r| r.id.as_str()).collect();
    assert_eq!(names, ["v", "en", "es", "cc"]);
    let cuts = all(&item, &pieces(&[4000]));
    let mpd = text(&item, &cuts);
    for absent in ["\"whole\"", "\"fr\"", "mp4a.40.2,", ",mp4a"] {
        assert!(!mpd.contains(absent), "{absent} in:\n{mpd}");
    }
    for name in ["whole/start.mp4", "whole/seg-0.m4s", "fr/seg-0.m4s"] {
        assert_eq!(ask(&item, &cuts, name), Answer::Missing, "{name}");
    }
}

#[test]
fn pictures_and_sound_apart_are_listed_side_by_side() {
    let mut hd = video("hd", 1280, 720, 9);
    hd.beside = vec!["a".to_string()];
    let audio = "audio/mp4;codecs=\"mp4a.40.2\"";
    let item = item(vec![
        hd,
        video("sd", 640, 360, 1),
        rendition("a", audio, 5, vec![sound("")]),
    ]);
    let names: Vec<&str> = listed(&item).iter().map(|r| r.id.as_str()).collect();
    assert_eq!(names, ["hd", "sd", "a"]);
    let cuts = all(&item, &pieces(&[4000]));
    let mpd = text(&item, &cuts);
    let sets: Vec<&str> = mpd.split("<AdaptationSet ").skip(1).collect();
    assert_eq!(sets.len(), 2, "{mpd}");
    assert_has(sets[0], "contentType=\"video\"");
    assert_eq!(sets[0].matches("<Representation ").count(), 2, "{mpd}");
    assert_eq!(
        sets[0].matches("codecs=\"avc1.64001f\"").count(),
        2,
        "{mpd}"
    );
    assert_has(sets[1], "contentType=\"audio\"");
    assert_has(
        sets[1],
        "<Representation id=\"a\" bandwidth=\"5\" codecs=\"mp4a.40.2\"",
    );
    assert!(matches!(
        ask(&item, &cuts, "a/seg-0.m4s"),
        Answer::Piece { rendition, .. } if rendition == "a"
    ));
}

#[test]
fn an_item_of_nothing_but_pictures_and_sound_in_one_is_refused_saying_why() {
    let item = item(vec![muxed("hd", 1280, 720, 9), muxed("sd", 640, 360, 1)]);
    assert!(listed(&item).is_empty());
    let refused = manifest(&item, &Cuts::new()).expect_err("nothing left");
    assert!(error::is_unsupported(&refused));
    assert!(refused.message().contains("holds both"), "{refused:?}");
    for name in ["manifest.mpd", "hd/seg-0.m4s"] {
        let lent = Lent {
            item: item.clone(),
            cuts: Cuts::new(),
        };
        let asked = Asked {
            name: name.to_string(),
            ..Asked::default()
        };
        let through = DashOutlet
            .answer(lent.into_object(), asked)
            .expect_err("nothing left");
        assert!(error::is_unsupported(&through));
        assert_eq!(through.message(), refused.message(), "{name}");
    }
}

#[test]
fn pictures_and_sound_say_their_codecs_and_text_need_not() {
    let whole = apart();
    let cut = pieces(&[1000]);
    assert!(manifest(&whole, &all(&whole, &cut)).is_ok());
    for (at, one) in whole.renditions.iter().enumerate() {
        let mut item = whole.clone();
        let essence = one.format.split(';').next().expect("a type").to_string();
        let is_text = essence == "text/vtt";
        item.renditions[at].format = essence;
        let written = manifest(&item, &all(&item, &cut));
        if is_text {
            assert!(written.is_ok(), "{}", one.id);
            continue;
        }
        let refused = written.expect_err("no codecs");
        assert!(error::is_unsupported(&refused));
        let names = format!("`{}`", one.id);
        assert!(refused.message().contains(&names), "{}", refused.message());
    }
}

#[test]
fn a_player_plans_by_the_length_a_piece_is_to_have_and_waits_out_a_long_one() {
    let item = live(vec![video("main", 1280, 720, 9)]);
    let told = |lengths: &[u64], aim_ms| {
        let cut = Pieces {
            aim_ms,
            zero_unix_ms: Some(ZERO),
            ..pieces(lengths)
        };
        let mpd = text(&item, &all(&item, &cut));
        let of = |name: &str| {
            let from = mpd.split_once(&format!(" {name}=\"PT")).expect(name).1;
            from.split_once('S').expect("seconds").0.to_string()
        };
        [
            of("minimumUpdatePeriod"),
            of("minBufferTime"),
            of("suggestedPresentationDelay"),
        ]
    };
    // The first piece of a stream, alone and with those after it.
    assert_eq!(told(&[2737], Some(2000)), ["2", "4", "6"]);
    assert_eq!(told(&[2737, 2000, 2000], Some(2000)), ["2", "4", "6"]);
    assert_eq!(told(&[2737, 2000, 2000], None), ["2", "4", "6"]);
    // One that takes longer than the delay would be waited for.
    assert_eq!(told(&[2000, 5000, 2000], Some(2000)), ["2", "4", "7"]);
}

#[test]
fn a_rate_is_needed_and_a_transport_stream_is_not_taken() {
    let mut bare = video("main", 1, 1, 1);
    bare.facts = Map::new();
    let item_of = item(vec![bare.clone()]);
    let cuts = all(&item_of, &pieces(&[1000]));
    let refused = manifest(&item_of, &cuts).expect_err("no rate");
    assert!(error::is_unsupported(&refused));

    bare.facts = map(&[(facts::BIT_RATE, 700)], &[]);
    let item_of = item(vec![bare.clone()]);
    assert_has(
        &text(&item_of, &all(&item_of, &pieces(&[1000]))),
        "bandwidth=\"700\"",
    );

    bare.format = "video/mp2t".to_string();
    let refused = manifest(&item(vec![bare]), &Cuts::new()).expect_err("not taken");
    assert!(error::is_unsupported(&refused));
}

#[test]
fn queries_stand_in_a_template_and_ids_are_made_fit() {
    let mut one = video("a b$", 1, 1, 1);
    one.query = Some("k=$Number$".to_string());
    let mut item = item(vec![one]);
    item.query = Some("t=1&u=<\"".to_string());
    let cuts = all(&item, &pieces(&[1000]));
    let mpd = text(&item, &cuts);
    assert_has(&mpd, "<Representation id=\"a_20b_24\"");
    assert_has(
        &mpd,
        "media=\"$RepresentationID$/seg-$Number$.m4s?t=1&amp;u=%3C%22&amp;k=%24Number%24\"",
    );
    assert!(matches!(
        ask(&item, &cuts, "a_20b_24/seg-0.m4s"),
        Answer::Piece { rendition, .. } if rendition == "a b$"
    ));
}

#[test]
fn a_name_it_did_not_write_is_missing() {
    let item = item(vec![video("hd", 1280, 720, 9), video("sd", 640, 360, 1)]);
    let cuts = all(&item, &pieces(&[1000, 1000]));
    let names = [
        "",
        "/",
        "..",
        "../manifest.mpd",
        "hd/../sd/seg-0.m4s",
        "%2e%2e/seg-0.m4s",
        "hd%2fseg-0.m4s",
        "hd/",
        "/seg-0.m4s",
        "seg-0.m4s",
        "hd",
        "hd/seg-.m4s",
        "hd/seg-00.m4s",
        "hd/seg--1.m4s",
        "hd/seg-2.m4s",
        "hd/seg-18446744073709551615.m4s",
        "hd/seg-99999999999999999999999999.m4s",
        "hd/seg-0.ts",
        "hd/seg-0.m4s.m4s",
        "HD/seg-0.m4s",
        "uhd/seg-0.m4s",
        "hd/part-0-0.m4s",
        "hd/init.mp4",
        "hd/manifest.mpd",
        "index.m3u8",
        "manifest.mpd/",
        "./manifest.mpd",
        "hd//seg-0.m4s",
        "hd\\seg-0.m4s",
        "\0",
    ];
    for name in names {
        assert_eq!(ask(&item, &cuts, name), Answer::Missing, "{name:?}");
    }
    let bits = [
        "hd", "sd", "/", "..", "seg-", "start", "-", ".", "m4s", "mp4", "mpd", "0", "1", "9",
        "%2e", "_",
    ];
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    for _ in 0..20_000 {
        let mut name = String::new();
        for _ in 0..1 + seed % 7 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            name.push_str(bits[(seed % bits.len() as u64) as usize]);
        }
        let real = ["hd", "sd"].iter().any(|of| {
            name == format!("{of}/start.mp4") || (0..2).any(|n| name == format!("{of}/seg-{n}.m4s"))
        }) || name == "manifest.mpd";
        assert_eq!(
            ask(&item, &cuts, &name) != Answer::Missing,
            real,
            "{name:?}"
        );
    }
}

#[test]
fn a_live_item_of_one_length_is_counted_by_number() {
    let item = live(vec![video("main", 1280, 720, 9)]);
    let cuts = all(&item, &window(100, 3, true));
    let mpd = text(&item, &cuts);
    assert_has(
        &mpd,
        "type=\"dynamic\" availabilityStartTime=\"2026-01-01T12:00:00.000Z\"",
    );
    assert_has(&mpd, "publishTime=\"2026-01-01T12:01:00.000Z\"");
    assert_has(&mpd, "minimumUpdatePeriod=\"PT32S\"");
    assert_has(&mpd, "timeShiftBufferDepth=\"PT12S\"");
    assert_has(&mpd, "suggestedPresentationDelay=\"PT12S\"");
    assert_has(&mpd, "startNumber=\"0\" duration=\"4000\"/>");
    assert_has(&mpd, &format!("<Period id=\"p{ZERO}\" start=\"PT0S\">"));
    assert_has(&mpd, "value=\"/now?a=1&amp;b=2\"/>");
    assert!(mpd.find("</Period>") < mpd.find("<UTCTiming"), "{mpd}");
    for absent in [
        "SegmentTimeline",
        "ServiceDescription",
        "availabilityTimeOffset",
        "mediaPresentationDuration",
    ] {
        assert!(!mpd.contains(absent), "{absent} in:\n{mpd}");
    }
    // A later window says the same count.
    let later = text(&item, &all(&item, &window(102, 3, true)));
    assert_has(&later, "startNumber=\"0\" duration=\"4000\"/>");

    let piece = |piece| Answer::Piece {
        rendition: "main".to_string(),
        piece,
        part: None,
    };
    assert_eq!(ask(&item, &cuts, "main/seg-102.m4s"), piece(102));
    assert_eq!(
        ask(&item, &cuts, "main/seg-103.m4s"),
        Answer::Later {
            rendition: "main".to_string(),
            piece: 103,
            part: None
        }
    );
    for name in ["main/seg-99.m4s", "main/seg-104.m4s"] {
        assert_eq!(ask(&item, &cuts, name), Answer::Missing, "{name}");
    }
}

#[test]
fn a_live_item_of_uneven_length_is_a_timeline() {
    let item = live(vec![video("main", 1280, 720, 9)]);
    for even in [false, true] {
        let mut cut = window(10, 3, even);
        // A host that holds to a length it did not keep is told piece by piece too.
        cut.pieces[1].length_ms = 3000;
        let mpd = text(&item, &all(&item, &cut));
        assert_has(&mpd, "startNumber=\"10\">");
        assert_has(&mpd, "<S t=\"44000\" d=\"3000\"/>");
        assert_has(&mpd, "minimumUpdatePeriod=\"PT4S\"");
        assert_eq!(mpd.matches("<S ").count(), 3, "{mpd}");
    }
    let cuts = all(&item, &window(10, 3, false));
    assert_eq!(ask(&item, &cuts, "main/seg-13.m4s"), Answer::Missing);
}

#[test]
fn parts_say_how_early_a_piece_may_be_asked_for() {
    let item = live(vec![video("main", 1280, 720, 9)]);
    let cuts = all(&item, &parted(10, 3, true));
    let mpd = text(&item, &cuts);
    assert_has(
        &mpd,
        "availabilityTimeOffset=\"3.000\" availabilityTimeComplete=\"false\"",
    );
    assert_has(&mpd, "<Latency target=\"3000\"/>");
    assert_has(&mpd, "suggestedPresentationDelay=\"PT3S\"");
    assert_has(&mpd, "minBufferTime=\"PT1S\"");
    assert!(
        mpd.find("<ServiceDescription") < mpd.find("<Period"),
        "{mpd}"
    );
    for number in [13, 14] {
        assert!(matches!(
            ask(&item, &cuts, &format!("main/seg-{number}.m4s")),
            Answer::Piece { piece, part: None, .. } if piece == number
        ));
    }
    assert_eq!(ask(&item, &cuts, "main/seg-15.m4s"), Answer::Missing);
    assert_eq!(ask(&item, &cuts, "main/part-12-0.m4s"), Answer::Missing);

    // As a timeline, the piece being made and the one after are in it already.
    let mpd = text(&item, &all(&item, &parted(10, 3, false)));
    assert_has(&mpd, "<S t=\"52000\" d=\"4000\"/>");
    assert_has(&mpd, "<S t=\"56000\" d=\"4000\"/>");
    assert_has(&mpd, "minimumUpdatePeriod=\"PT1S\"");
}

/// A piece of 700 ms being made, the first there is, half a second of it had, and so many of 2 s named after it.
fn begun(ahead: usize) -> Pieces {
    let part = Part {
        length_ms: 500,
        begins: true,
    };
    Pieces {
        making: Some(Making {
            number: 40,
            start_ms: 9300,
            parts: vec![part],
            length_ms: Some(700),
            ..Making::default()
        }),
        part_ms: Some(500),
        zero_unix_ms: Some(ZERO),
        aim_ms: Some(2000),
        ahead_ms: Some(vec![2000; ahead]),
        ..Pieces::default()
    }
}

/// The start and length of each piece a timeline lists.
fn stretches(mpd: &str) -> Vec<(u64, u64)> {
    let number = |text: &str, name: &str| {
        let said = text.split_once(name).expect("said").1;
        let said = said.split_once('"').expect("ended").0;
        said.parse().expect("a number")
    };
    mpd.split("<S ")
        .skip(1)
        .map(|s| (number(s, "t=\""), number(s, "d=\"")))
        .collect()
}

#[test]
fn the_first_piece_is_listed_while_it_is_made_where_the_host_says_its_length() {
    let item = live(vec![video("main", 1280, 720, 9)]);
    let cut = begun(1);
    let cuts = all(&item, &cut);
    let mpd = text(&item, &cuts);
    assert_eq!(stretches(&mpd), [(9300, 700), (10_000, 2000)], "{mpd}");
    assert_has(&mpd, "startNumber=\"40\">");
    assert_has(&mpd, "availabilityStartTime=\"2026-01-01T12:00:00.000Z\"");
    // By the length a piece is to have, not by the short one there is.
    assert_has(
        &mpd,
        "availabilityTimeOffset=\"1.500\" availabilityTimeComplete=\"false\"",
    );
    assert_has(&mpd, "minimumUpdatePeriod=\"PT0.500S\"");
    assert_has(&mpd, "suggestedPresentationDelay=\"PT1.500S\"");
    assert!(!mpd.contains(" duration=") && !mpd.contains(" r="), "{mpd}");
    for number in [40, 41] {
        assert!(matches!(
            ask(&item, &cuts, &format!("main/seg-{number}.m4s")),
            Answer::Piece { piece, part: None, .. } if piece == number
        ));
    }
    assert_eq!(ask(&item, &cuts, "main/seg-42.m4s"), Answer::Missing);

    // Without its length, or without parts to be had of it, there is nothing to list.
    let mut unsaid = cut.clone();
    unsaid.making.as_mut().expect("being made").length_ms = None;
    let mut unparted = cut;
    unparted.part_ms = None;
    for cut in [unsaid, unparted] {
        let mpd = text(&item, &all(&item, &cut));
        assert!(!mpd.contains("Representation"), "{mpd}");
    }
}

#[test]
fn a_timeline_that_names_pieces_ahead_is_read_again_before_they_are_used() {
    let item = live(vec![video("main", 1280, 720, 9)]);
    // One piece ahead is a read for each part; of more, half of those past the first are left when it is.
    for (ahead, update) in [(0, "PT0.500S"), (1, "PT0.500S"), (5, "PT4S"), (9, "PT8S")] {
        let mpd = text(&item, &all(&item, &begun(ahead)));
        assert_has(&mpd, &format!("minimumUpdatePeriod=\"{update}\""));
        assert_eq!(stretches(&mpd).len(), ahead + 1, "{mpd}");
    }
    // The rendition that names the least is the one that is waited for.
    let two = live(vec![video("hd", 1280, 720, 9), video("sd", 640, 360, 1)]);
    let mut cuts = all(&two, &begun(9));
    cuts.insert("sd".to_string(), begun(5));
    assert_has(&text(&two, &cuts), "minimumUpdatePeriod=\"PT4S\"");

    // With pieces that are whole, those named follow the one being made, each where the one before ends.
    let mut cut = begun(3);
    let whole = |number, start_ms, length_ms| Piece {
        number,
        start_ms,
        length_ms,
        ..Piece::default()
    };
    cut.pieces = vec![whole(40, 9300, 700), whole(41, 10_000, 2000)];
    let making = cut.making.as_mut().expect("being made");
    (making.number, making.start_ms, making.length_ms) = (42, 12_000, Some(2000));
    let cuts = all(&item, &cut);
    let mpd = text(&item, &cuts);
    let from = [
        (9300, 700),
        (10_000, 2000),
        (12_000, 2000),
        (14_000, 2000),
        (16_000, 2000),
        (18_000, 2000),
    ];
    assert_eq!(stretches(&mpd), from, "{mpd}");
    assert_has(&mpd, "availabilityTimeOffset=\"1.500\"");
    // A window of what is had already would leave out what is played before the next read.
    assert_has(&mpd, "timeShiftBufferDepth=\"PT6S\"");
}

#[test]
fn a_clock_that_began_again_is_another_period() {
    let item = live(vec![video("main", 1280, 720, 9)]);
    let mut cut = window(10, 4, false);
    cut.pieces[2].start_ms = 0;
    cut.pieces[2].jumped = true;
    cut.pieces[3].start_ms = 4000;
    cut.zero_unix_ms = Some(ZERO + 56_000);
    let mpd = text(&item, &all(&item, &cut));
    assert_has(&mpd, &format!("<Period id=\"p{}\"", ZERO + 56_000));
    assert_has(&mpd, "availabilityStartTime=\"2026-01-01T12:00:56.000Z\"");
    assert_has(&mpd, "startNumber=\"12\">");
    assert_eq!(mpd.matches("<S ").count(), 2, "{mpd}");
}

#[test]
fn renditions_share_one_beginning_and_one_off_the_count_is_a_timeline() {
    let item = live(vec![video("hd", 1280, 720, 9), video("sd", 640, 360, 1)]);
    let mut cuts = all(&item, &window(10, 3, true));
    let mut other = window(10, 3, true);
    for piece in &mut other.pieces {
        piece.start_ms += 40;
    }
    cuts.insert("sd".to_string(), other);
    let mpd = text(&item, &cuts);
    assert_has(&mpd, "startNumber=\"0\" duration=\"4000\"/>");
    let sd = &mpd[mpd.find("id=\"sd\"").expect("the other")..];
    assert_has(sd, "<S t=\"40040\" d=\"4000\"/>");
}

#[test]
fn a_live_list_that_ended_and_one_with_nothing_yet() {
    let item = live(vec![video("main", 1280, 720, 9)]);
    let mut cut = parted(10, 3, true);
    cut.ended = true;
    let cuts = all(&item, &cut);
    let mpd = text(&item, &cuts);
    assert_has(&mpd, "mediaPresentationDuration=\"PT52S\"");
    for absent in [
        "minimumUpdatePeriod",
        "ServiceDescription",
        "availabilityTimeOffset",
    ] {
        assert!(!mpd.contains(absent), "{absent} in:\n{mpd}");
    }
    assert_eq!(ask(&item, &cuts, "main/seg-13.m4s"), Answer::Missing);

    let mpd = text(&item, &all(&item, &Pieces::default()));
    assert!(!mpd.contains("AdaptationSet"), "{mpd}");
    assert_has(&mpd, "<Period id=");

    // Nothing whole yet: a count can say where its pieces will be, a timeline cannot.
    let mut first = parted(0, 0, true);
    assert_has(&text(&item, &all(&item, &first)), "duration=\"4000\"");
    first.even_ms = None;
    let mpd = text(&item, &all(&item, &first));
    assert!(!mpd.contains("Representation"), "{mpd}");

    let mut no_zero = window(10, 3, true);
    no_zero.zero_unix_ms = None;
    let refused = manifest(&item, &all(&item, &no_zero)).expect_err("no zero");
    assert!(error::is_unsupported(&refused));
    let mut no_now = item.clone();
    no_now.now_unix_ms = None;
    let refused = manifest(&no_now, &all(&no_now, &window(10, 3, true))).expect_err("no clock");
    assert!(error::is_unsupported(&refused));
}

#[test]
fn a_piece_being_made_that_does_not_begin_takes_the_claim_with_it() {
    let item = live(vec![whole_start(video("main", 1280, 720, 9))]);
    for even in [true, false] {
        let cut = parted(10, 3, even);
        assert_has(&text(&item, &all(&item, &cut)), "startWithSAP=\"1\"");

        let mut listed = cut.clone();
        listed.pieces[1].parts[0].begins = false;
        let mpd = text(&item, &all(&item, &listed));
        assert!(!mpd.contains("startWithSAP"), "even {even}:\n{mpd}");

        // It is asked for as it is made, so what is claimed of pieces is claimed of it.
        let mut made = cut.clone();
        made.making.as_mut().expect("being made").parts[0].begins = false;
        let mpd = text(&item, &all(&item, &made));
        assert!(!mpd.contains("startWithSAP"), "even {even}:\n{mpd}");
    }
}

#[test]
fn a_rendition_still_on_an_older_clock_is_left_out_until_its_own_begins_again() {
    let item = live(vec![video("hd", 1280, 720, 9), video("sd", 640, 360, 1)]);
    let at = |zero| Pieces {
        zero_unix_ms: Some(zero),
        ..window(10, 3, false)
    };
    let zeros = |hd, sd| Cuts::from([("hd".to_string(), at(hd)), ("sd".to_string(), at(sd))]);
    let new = ZERO + 20_000;

    let cuts = zeros(new, ZERO);
    let mpd = text(&item, &cuts);
    assert_has(&mpd, "availabilityStartTime=\"2026-01-01T12:00:20.000Z\"");
    assert_has(&mpd, "id=\"hd\"");
    assert!(!mpd.contains("id=\"sd\""), "{mpd}");
    // Its names still say what they said: the list is what leaves it out.
    assert!(matches!(
        ask(&item, &cuts, "sd/seg-12.m4s"),
        Answer::Piece { piece: 12, .. }
    ));
    // Whichever of the two it is.
    let mpd = text(&item, &zeros(ZERO, new));
    assert_has(&mpd, "id=\"sd\"");
    assert!(!mpd.contains("id=\"hd\""), "{mpd}");

    // Zeros no further apart than the usual piece, 4 s, differ by how each was measured.
    for apart in [0, 300, 4000] {
        let mpd = text(&item, &zeros(new, new - apart));
        assert_eq!(
            mpd.matches("<Representation ").count(),
            2,
            "{apart}:\n{mpd}"
        );
    }
    let mpd = text(&item, &zeros(new, new - 4001));
    assert_eq!(mpd.matches("<Representation ").count(), 1, "{mpd}");
}

#[test]
fn a_clock_with_nothing_to_list_yet_does_not_date_the_manifest() {
    let item = live(vec![video("hd", 1280, 720, 9), video("sd", 640, 360, 1)]);
    let mut cuts = all(&item, &window(10, 3, false));
    // Begun again, with its first piece still being made: a timeline has nothing of it.
    let just = Pieces {
        making: Some(Making {
            number: 13,
            ..Making::default()
        }),
        zero_unix_ms: Some(ZERO + 20_000),
        ..Pieces::default()
    };
    cuts.insert("hd".to_string(), just);
    let mpd = text(&item, &cuts);
    assert_has(&mpd, "availabilityStartTime=\"2026-01-01T12:00:00.000Z\"");
    assert_has(&mpd, "id=\"sd\"");
    assert!(!mpd.contains("id=\"hd\""), "{mpd}");
}

#[test]
fn the_sound_to_begin_with_is_one_that_is_listed() {
    let mut renditions = apart().renditions;
    renditions[0].beside.push("fr".to_string());
    let audio = "audio/mp4;codecs=\"mp4a.40.2\"";
    renditions.push(rendition("fr", audio, 96_000, vec![sound("fr")]));
    let item = live(renditions);
    let mut cuts = all(&item, &window(10, 3, false));
    // The first sound, the one a player would begin with, is still on the clock before.
    let before = Pieces {
        zero_unix_ms: Some(ZERO - 20_000),
        ..window(10, 3, false)
    };
    cuts.insert("en".to_string(), before);
    let mpd = text(&item, &cuts);
    assert!(!mpd.contains("id=\"en\""), "{mpd}");
    assert_eq!(mpd.matches("value=\"main\"").count(), 1, "{mpd}");
    let next = mpd
        .split("<AdaptationSet ")
        .find(|set| set.contains("lang=\"es\""))
        .expect("the next sound");
    assert_has(next, "value=\"main\"");
}

#[test]
fn a_film_is_not_listed_as_its_sound() {
    let audio = rendition("a", "audio/mp4;codecs=\"mp4a.40.2\"", 5, vec![sound("")]);
    let film = item(vec![muxed("hd", 1280, 720, 9), audio.clone()]);
    assert!(listed(&film).is_empty());
    let refused = manifest(&film, &Cuts::new()).expect_err("only its sound is apart");
    assert!(error::is_unsupported(&refused));
    assert!(refused.message().contains("holds both"), "{refused:?}");
    for name in ["manifest.mpd", "a/seg-0.m4s"] {
        let lent = Lent {
            item: film.clone(),
            cuts: Cuts::new(),
        };
        let asked = Asked {
            name: name.to_string(),
            ..Asked::default()
        };
        let through = DashOutlet
            .answer(lent.into_object(), asked)
            .expect_err("nothing to list");
        assert_eq!(through.message(), refused.message(), "{name}");
    }

    // Nor where its pictures are in no format taken here.
    let mut other = video("hd", 1280, 720, 9);
    other.format = "video/x-matroska".to_string();
    let film = item(vec![other, audio.clone()]);
    let refused = manifest(&film, &Cuts::new()).expect_err("its pictures are not taken");
    assert!(error::is_unsupported(&refused));
    assert!(refused.message().contains("pictures"), "{refused:?}");

    // What has no pictures at all is sound.
    let only = item(vec![audio]);
    let mpd = text(&only, &all(&only, &pieces(&[4000])));
    assert_has(&mpd, "contentType=\"audio\"");
}

#[test]
fn a_set_of_pictures_is_said_to_begin_only_where_the_host_states_it_of_every_one() {
    let claims = |renditions: Vec<Rendition>| {
        let item = item(renditions);
        let mpd = text(&item, &all(&item, &pieces(&[4000])));
        // Nothing else is said in its place.
        assert_eq!(
            mpd.contains("startWithSAP"),
            mpd.contains("startWithSAP=\"1\"")
        );
        mpd.contains("startWithSAP")
    };
    let hd = video("hd", 1280, 720, 9);
    let sd = video("sd", 640, 360, 1);
    assert!(claims(vec![
        whole_start(hd.clone()),
        whole_start(sd.clone())
    ]));
    assert!(!claims(vec![hd.clone(), sd.clone()]));
    // One of a set not stated takes it from the set.
    assert!(!claims(vec![whole_start(hd.clone()), sd.clone()]));
    assert!(!claims(vec![hd.clone(), whole_start(sd.clone())]));

    let mut of_track = hd.clone();
    of_track.tracks[0].facts.set(facts::WHOLE_START, true);
    assert!(claims(vec![of_track]));
    let mut no = hd.clone();
    no.facts.set(facts::WHOLE_START, false);
    assert!(!claims(vec![no]));

    // A live item is no different.
    let live_item = live(vec![hd]);
    let mpd = text(&live_item, &all(&live_item, &window(10, 3, true)));
    assert!(!mpd.contains("startWithSAP"), "{mpd}");

    // Sound and text hold no picture: their sets are claimed without a word from the host.
    let item = apart();
    let mpd = text(&item, &all(&item, &pieces(&[4000])));
    let sets: Vec<&str> = mpd.split("<AdaptationSet ").skip(1).collect();
    assert_eq!(sets.len(), 4, "{mpd}");
    assert!(!sets[0].contains("startWithSAP"), "{mpd}");
    for set in &sets[1..] {
        assert_has(set, "startWithSAP=\"1\"");
    }
}
