//! The committed description, `include/cibucan-media.kinds.json`, is what this build describes: the document Guatiao's
//! generators read to write the kinds for other languages, so an engine needs no Rust. Regenerate it with
//!
//! ```text
//! CIBUCAN_WRITE_KINDS=1 cargo test -p cibucan-media --test description_is_current
//! ```

use std::path::PathBuf;

use cibucan_media::KINDS;
use cibucan_media::guatiao::library::kind::{kind_document, undescribed_kinds};
use cibucan_media::guatiao::{Alloc, Value};
use guatiao_serde::Presentation;
use guatiao_serde::text::json;

fn rendered() -> String {
    let document = kind_document(KINDS);
    let value: Value = json::from_str(&document, Alloc::rust(), Presentation::new())
        .expect("a kind's description is JSON");
    let mut text = json::to_string_pretty(&value, Presentation::new()).expect("written");
    text.push('\n');
    text
}

fn path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("include/cibucan-media.kinds.json")
}

#[test]
fn the_committed_description_is_what_this_build_describes() {
    let fresh = rendered();
    if std::env::var_os("CIBUCAN_WRITE_KINDS").is_some() {
        let parent = path()
            .parent()
            .map(std::path::Path::to_path_buf)
            .expect("a directory");
        std::fs::create_dir_all(parent).expect("its directory is made");
        std::fs::write(path(), &fresh).expect("the description is written");
    }
    let committed = std::fs::read_to_string(path()).expect("the description is committed");
    assert!(
        committed == fresh,
        "the committed description is not what this build describes. Regenerate it:\n  \
         CIBUCAN_WRITE_KINDS=1 cargo test -p cibucan-media --test description_is_current"
    );
}

#[test]
fn every_kind_is_described_once() {
    let names = ["cibucan_media_session"];
    let document = kind_document(KINDS);
    assert_eq!(
        undescribed_kinds(&document, names).expect("a kind document"),
        Vec::<&str>::new()
    );
    assert_eq!(KINDS.len(), names.len(), "KINDS lists each kind once");
}
