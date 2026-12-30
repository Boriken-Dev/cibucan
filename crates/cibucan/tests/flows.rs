//! The core's contract: it names no medium, its `unsafe` is in one file, its kinds are the tables built steps were
//! built against, and its committed description is what this build describes.

use std::path::{Path, PathBuf};

use cibucan::guatiao::library::Kind;
use cibucan::guatiao::library::kind::{kind_document, undescribed_kinds};
use cibucan::guatiao::{Alloc, List, Map, Schema, ToValue, Value};
use cibucan::{
    FoundEvents, FoundWatch, KINDS, Listing, Outlet, Receivers, Remote, RemoteEvents, Run, Signal,
    Step, Target,
};
use guatiao_serde::Presentation;
use guatiao_serde::text::json;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir)
        .expect("a directory")
        .filter_map(Result::ok)
    {
        let path = entry.path();
        if path.is_dir() {
            files(&path, out);
        } else if path
            .extension()
            .is_some_and(|ext| ext == "rs" || ext == "md" || ext == "toml")
        {
            out.push(path);
        }
    }
}

/// Words a core of flows never says: a medium, a codec, a file type, an engine.
const MEDIA_WORDS: &[&str] = &[
    "video",
    "videos",
    "audio",
    "picture",
    "pictures",
    "image",
    "images",
    "photo",
    "photos",
    "sound",
    "sounds",
    "music",
    "movie",
    "film",
    "frame",
    "frames",
    "pixel",
    "pixels",
    "codec",
    "codecs",
    "jpeg",
    "jpg",
    "png",
    "webp",
    "gif",
    "heic",
    "mp4",
    "mkv",
    "matroska",
    "h264",
    "hevc",
    "av1",
    "aac",
    "mp3",
    "mime",
    "ffmpeg",
    "subtitle",
    "subtitles",
    "pdf",
    "csv",
];

#[test]
fn the_core_names_no_medium_codec_file_type_or_engine() {
    let mut paths = vec![
        root().join("README.md"),
        root().join("AGENTS.md"),
        root().join("Cargo.toml"),
    ];
    files(&root().join("src"), &mut paths);
    let mut found = Vec::new();
    for path in paths {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for (line_at, line) in text.lines().enumerate() {
            let lower = line.to_lowercase();
            for word in lower.split(|c: char| !c.is_ascii_alphanumeric()) {
                if MEDIA_WORDS.contains(&word) {
                    found.push(format!("{}:{}: {word}", path.display(), line_at + 1));
                }
            }
        }
    }
    assert!(
        found.is_empty(),
        "the core names media:\n{}",
        found.join("\n")
    );
}

#[test]
fn unsafe_is_in_the_one_file_that_needs_it() {
    // `raw.rs`: a unit's layout, the owner table it is given back through, and the view of a slot's bytes as units.
    // No safe API reads a peer's `repr(C)` records out of bytes or calls a function pointer they carry.
    let allowed = [root().join("src").join("raw.rs")];
    let mut paths = Vec::new();
    files(&root().join("src"), &mut paths);
    for path in paths
        .iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
    {
        let text = std::fs::read_to_string(path).expect("readable");
        let has = text
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .any(|line| line.contains("unsafe ") || line.contains("unsafe{"));
        assert_eq!(has, allowed.contains(path), "{}", path.display());
    }
}

fn table<K: ?Sized + Kind>() -> (&'static str, bool, u32) {
    (K::NAME, K::OBJECT, K::FLOOR_HASH)
}

#[test]
fn every_kind_has_the_table_built_steps_were_built_against() {
    let tables = [
        table::<dyn Step>(),
        table::<dyn Run>(),
        table::<dyn Signal>(),
        table::<dyn Target>(),
        table::<dyn Outlet>(),
        table::<dyn Listing>(),
        table::<dyn Receivers>(),
        table::<dyn Remote>(),
        table::<dyn RemoteEvents>(),
        table::<dyn FoundEvents>(),
        table::<dyn FoundWatch>(),
    ];
    assert_eq!(
        tables, PINNED,
        "a slot of a kind was added, removed or changed: every step built before this change is now refused at load"
    );
}

const PINNED: [(&str, bool, u32); 11] = [
    ("cibucan_converter", false, 2_246_187_106),
    ("cibucan_run", true, 2_210_935_257),
    ("cibucan_signal", true, 285_977_336),
    ("cibucan_target", true, 1_993_324_860),
    ("cibucan_outlet", false, 3_837_283_314),
    ("cibucan_listing", true, 2_561_230_587),
    ("cibucan_receivers", false, 2_915_310_128),
    ("cibucan_remote", true, 2_510_913_913),
    ("cibucan_remote_events", true, 2_110_123_486),
    ("cibucan_found_events", true, 1_008_618_378),
    ("cibucan_found_watch", true, 3_614_811_017),
];

fn required<T: Schema>() -> Vec<String> {
    let schema = T::schema().expect("a model has a schema");
    let map: &Map = (&schema).try_into().expect("a model's schema is a map");
    let mut keys: Vec<String> = match map.get("required") {
        None => Vec::new(),
        Some(list) => {
            let list: &[Value] = list.try_into().expect("required is a list");
            list.iter()
                .map(|key| <&str>::try_from(key).expect("text").to_string())
                .collect()
        }
    };
    keys.sort();
    keys
}

#[test]
fn every_model_requires_the_keys_built_steps_send() {
    use cibucan::model::*;
    use cibucan::outlet::{Asked, Item, Making, OutletInfo, Part, Piece, Pieces, Rendition, Track};
    use cibucan::plan::{Plan, Request, Source, Stage, Want};
    let found = vec![
        ("Described", required::<Described>()),
        ("Limit", required::<Limit>()),
        ("Obeys", required::<Obeys>()),
        ("Input", required::<Input>()),
        ("Output", required::<Output>()),
        ("Need", required::<Need>()),
        ("Cost", required::<Cost>()),
        ("Edge", required::<Edge>()),
        ("Edges", required::<Edges>()),
        ("Open", required::<Open>()),
        ("Progress", required::<Progress>()),
        ("Notice", required::<Notice>()),
        ("Want", required::<Want>()),
        ("Request", required::<Request>()),
        ("Source", required::<Source>()),
        ("Stage", required::<Stage>()),
        ("Plan", required::<Plan>()),
        ("OutletInfo", required::<OutletInfo>()),
        ("Asked", required::<Asked>()),
        ("Item", required::<Item>()),
        ("Rendition", required::<Rendition>()),
        ("Track", required::<Track>()),
        ("Pieces", required::<Pieces>()),
        ("Piece", required::<Piece>()),
        ("Making", required::<Making>()),
        ("Part", required::<Part>()),
    ];
    let keys = |list: &[&str]| {
        list.iter()
            .map(|key| key.to_string())
            .collect::<Vec<String>>()
    };
    let pinned = vec![
        ("Described", keys(&["form"])),
        ("Limit", keys(&["compare", "property", "value"])),
        ("Obeys", keys(&["property"])),
        ("Input", keys(&["forms"])),
        ("Output", keys(&["form"])),
        ("Need", keys(&["kind"])),
        ("Cost", keys(&[])),
        ("Edge", keys(&["gives", "name", "takes"])),
        ("Edges", keys(&["step"])),
        ("Open", keys(&["edges"])),
        ("Progress", keys(&[])),
        ("Notice", keys(&["component", "text"])),
        ("Want", keys(&["form"])),
        ("Request", keys(&["have", "want"])),
        ("Source", keys(&["at"])),
        ("Stage", keys(&["edges", "inputs", "step"])),
        ("Plan", keys(&["cost", "outputs", "stages"])),
        (
            "OutletInfo",
            keys(&["entry", "format", "id", "takes", "title"]),
        ),
        ("Asked", keys(&["name"])),
        ("Item", keys(&["renditions"])),
        ("Rendition", keys(&["format", "id"])),
        ("Track", keys(&["kind"])),
        ("Pieces", keys(&["pieces"])),
        ("Piece", keys(&["length_ms", "number", "start_ms"])),
        ("Making", keys(&["number", "start_ms"])),
        ("Part", keys(&["length_ms"])),
    ];
    assert_eq!(
        found, pinned,
        "a model's required keys changed: steps already built send the old ones"
    );
}

/// A schema without its descriptions, which are words for a person and may change.
fn undescribed(schema: &Value) -> Value {
    if let Ok(map) = <&Map>::try_from(schema) {
        let kept = map.iter().filter(|entry| {
            // A field of that name has a schema under it, and stays.
            entry.key() != "description" || <&str>::try_from(entry.value()).is_err()
        });
        return kept
            .map(|entry| (entry.key(), undescribed(entry.value())))
            .collect::<Map>()
            .into();
    }
    if let Ok(list) = <&[Value]>::try_from(schema) {
        return list.iter().map(undescribed).collect::<List>().into();
    }
    schema.clone()
}

/// Every model's schema by its name, and each answer an outlet gives as the value it crosses as, which has no schema.
fn models() -> String {
    use cibucan::model::*;
    use cibucan::outlet::{
        Answer, Asked, Item, Making, OutletInfo, Part, Piece, Pieces, Rendition, Track,
    };
    use cibucan::plan::{Plan, Request, Source, Stage, Tee, Want};
    use cibucan::receivers::*;
    let mut all = Map::new();
    macro_rules! schemas {
        ($($model:ident),* $(,)?) => {$(
            let schema = $model::schema().expect("a model has a schema");
            all.set(stringify!($model), undescribed(&schema));
        )*};
    }
    schemas!(
        Described,
        Limit,
        Obeys,
        Input,
        Output,
        Need,
        Cost,
        Edge,
        Edges,
        Open,
        Ask,
        Progress,
        Notice,
        Want,
        Request,
        Source,
        Stage,
        Tee,
        Plan,
        OutletInfo,
        Asked,
        Item,
        Rendition,
        Track,
        Pieces,
        Piece,
        Making,
        Part,
        Range,
        ReceiversInfo,
        Found,
        FindFailure,
        FindCause,
        Receiver,
        Shape,
        Takes,
        TrackTakes,
        Media,
        MediaTrack,
        Action,
        RemoteState,
        Playing,
        RemoteTrack,
        Phase,
        Failure,
        FailureCause,
    );
    let rendition = || "a".to_string();
    let answers = [
        Answer::Text {
            format: "b/c".to_string(),
            body: "d".to_string(),
            keep_ms: 1,
        },
        Answer::Start {
            rendition: rendition(),
        },
        Answer::Piece {
            rendition: rendition(),
            piece: 2,
            part: Some(3),
        },
        Answer::Later {
            rendition: rendition(),
            piece: 4,
            part: Some(5),
        },
        Answer::Missing,
    ];
    let answers = answers
        .iter()
        .map(|answer| answer.to_value().expect("an answer is a value"));
    all.set("Answer", Value::from(answers.collect::<List>()));
    let commands = [
        Command::Play,
        Command::Pause,
        Command::Seek { ms: 10 },
        Command::LiveEdge,
        Command::Volume { level: 500 },
        Command::Mute { muted: true },
        Command::Track {
            kind: "text".into(),
            id: Some("one".into()),
        },
        Command::Stop,
    ];
    all.set(
        "Command",
        Value::from(
            commands
                .iter()
                .map(|command| command.to_value().expect("command"))
                .collect::<List>(),
        ),
    );
    pretty(&Value::from(all))
}

/// A model's field that is optional may be left out by who sends it, and one of another name or type is then lost
/// without a word: so each model is pinned whole, in `tests/models.json`. Written anew, for a change that is meant, by
/// `CIBUCAN_WRITE_MODELS=1 cargo test -p cibucan --features testing --test flows`.
#[test]
fn every_model_is_the_one_built_steps_were_built_against() {
    let path = root().join("tests").join("models.json");
    let fresh = models();
    if std::env::var_os("CIBUCAN_WRITE_MODELS").is_some() {
        std::fs::write(&path, &fresh).expect("written");
    }
    let committed = std::fs::read_to_string(&path).expect("committed");
    let changed: Vec<(&str, &str)> = committed
        .lines()
        .zip(fresh.lines())
        .filter(|(old, new)| old != new)
        .take(3)
        .collect();
    assert!(
        committed == fresh,
        "a model changed, and steps already built still send and read the old one; the first lines that differ: \
         {changed:#?}"
    );
}

/// The two sides of a boundary are built at different times: a word only the newer one knows is kept, and does not
/// lose the state around it.
#[test]
fn a_word_of_a_newer_receiver_is_read_kept_and_written_back() {
    use cibucan::guatiao::FromValue;
    use cibucan::receivers::{Action, FailureCause, Phase, RemoteState};

    let document =
        r#"{"phase":"rewinding","can":["pause","shuffle"],"failed":{"why":"quota","reason":"r"}}"#;
    let value = json::from_str(document, Alloc::rust(), Presentation::new()).expect("JSON");
    let state = RemoteState::from_value(&value).expect("read");
    assert_eq!(state.phase, Phase::Other("rewinding".into()));
    assert_eq!(state.can, [Action::Pause, Action::Other("shuffle".into())]);
    let cause = state.failed.as_ref().map(|failed| failed.why.clone());
    assert_eq!(cause, Some(FailureCause::Other("quota".into())));

    let written = state.to_value().expect("written");
    let text = json::to_string(&written, Presentation::new()).expect("written");
    for word in [r#""rewinding""#, r#""shuffle""#, r#""quota""#] {
        assert!(text.contains(word), "{word} in {text}");
    }
    assert_eq!(
        RemoteState::from_value(&written).expect("read again"),
        state
    );
}

fn pretty(value: &Value) -> String {
    let mut text = json::to_string_pretty(value, Presentation::new()).expect("written");
    text.push('\n');
    text
}

fn rendered() -> String {
    let document = kind_document(KINDS);
    let value: Value = json::from_str(&document, Alloc::rust(), Presentation::new()).expect("JSON");
    pretty(&value)
}

/// The committed description, `include/cibucan.kinds.json`: what Guatiao's generators read to write the kinds for
/// other languages. Regenerate it with `CIBUCAN_WRITE_KINDS=1 cargo test -p cibucan --features testing --test flows`.
#[test]
fn the_committed_description_is_what_this_build_describes() {
    let path = root().join("include").join("cibucan.kinds.json");
    let fresh = rendered();
    if std::env::var_os("CIBUCAN_WRITE_KINDS").is_some() {
        std::fs::create_dir_all(root().join("include")).expect("made");
        std::fs::write(&path, &fresh).expect("written");
    }
    let committed = std::fs::read_to_string(&path).expect("committed");
    assert!(
        committed == fresh,
        "regenerate: CIBUCAN_WRITE_KINDS=1 cargo test -p cibucan --features testing --test flows"
    );
    let names = [
        "cibucan_converter",
        "cibucan_run",
        "cibucan_signal",
        "cibucan_target",
        "cibucan_outlet",
        "cibucan_listing",
        "cibucan_receivers",
        "cibucan_remote",
        "cibucan_remote_events",
        "cibucan_found_events",
        "cibucan_found_watch",
    ];
    assert_eq!(
        undescribed_kinds(&kind_document(KINDS), names).expect("a document"),
        Vec::<&str>::new()
    );
}
