//! The contract, pinned.
//!
//! An engine built against this crate keeps working with a newer host only while two things hold, and neither is
//! checked by the compiler:
//!
//! - the **tables**: each kind's name and the hash Guatiao takes over every slot's name and argument and return types
//!   as written, defaulted slots included;
//! - the **required keys** of each model: a field that is neither an `Option` nor defaulted.
//!
//! These tests record both. A failure here is not a test to update in passing: it means every engine already built
//! stops loading (a table) or starts failing at its first call (a key).

use cibucan::guatiao::library::Kind;
use cibucan::guatiao::{Map, Schema, Value};
use cibucan::models::{
    Abilities, Ability, Cost, Device, DeviceFailure, Media, Notice, SessionInfo, Spec, StreamInfo,
    StreamSpec,
};
use cibucan::plan::{Accept, Change, Request, Way};
use cibucan::{Converter, Limits, Range, Session};

fn table<K: ?Sized + Kind>() -> (&'static str, bool, u32) {
    (K::NAME, K::OBJECT, K::FLOOR_HASH)
}

#[test]
fn every_kind_has_the_table_built_engines_were_built_against() {
    let tables = [table::<dyn Converter>(), table::<dyn Session>()];
    assert_eq!(
        tables, PINNED,
        "a slot of a kind was added, removed or changed, or a type one of them names was renamed: every engine built \
         before this change is now refused at load, whether or not the slot has a default body."
    );
}

const PINNED: [(&str, bool, u32); 2] = [
    ("cibucan_converter", false, 1_481_934_529),
    ("cibucan_session", true, 1_386_023_591),
];

/// The keys a model's schema requires, sorted.
fn required<T: Schema>() -> Vec<String> {
    let schema = T::schema().expect("a model has a schema");
    let map: &Map = (&schema).try_into().expect("a model's schema is a map");
    let mut keys: Vec<String> = match map.get("required") {
        None => Vec::new(),
        Some(list) => {
            let list: &[Value] = list.try_into().expect("required is a list");
            list.iter()
                .map(|key| {
                    <&str>::try_from(key)
                        .expect("a required key is text")
                        .to_string()
                })
                .collect()
        }
    };
    keys.sort();
    keys
}

#[test]
fn every_model_requires_the_keys_built_engines_send() {
    let found: Vec<(&str, Vec<String>)> = vec![
        ("Abilities", required::<Abilities>()),
        ("Ability", required::<Ability>()),
        ("Device", required::<Device>()),
        ("DeviceFailure", required::<DeviceFailure>()),
        ("Cost", required::<Cost>()),
        ("Spec", required::<Spec>()),
        ("StreamSpec", required::<StreamSpec>()),
        ("StreamInfo", required::<StreamInfo>()),
        ("Media", required::<Media>()),
        ("SessionInfo", required::<SessionInfo>()),
        ("Notice", required::<Notice>()),
        ("Limits", required::<Limits>()),
        ("Range", required::<Range>()),
        ("Accept", required::<Accept>()),
        ("Request", required::<Request>()),
        ("Change", required::<Change>()),
        ("Way", required::<Way>()),
    ];
    let keys = |list: &[&str]| {
        list.iter()
            .map(|key| key.to_string())
            .collect::<Vec<String>>()
    };
    let pinned: Vec<(&str, Vec<String>)> = vec![
        ("Abilities", keys(&["engine"])),
        ("Ability", keys(&["from", "to"])),
        ("Device", keys(&["id", "kind", "name"])),
        ("DeviceFailure", keys(&["device", "reason", "tried"])),
        ("Cost", keys(&[])),
        ("Spec", keys(&["from", "to"])),
        ("StreamSpec", keys(&[])),
        ("StreamInfo", keys(&[])),
        ("Media", keys(&["format"])),
        ("SessionInfo", keys(&["output"])),
        ("Notice", keys(&["component", "text"])),
        ("Limits", keys(&[])),
        ("Range", keys(&["axis", "start"])),
        ("Accept", keys(&["format"])),
        ("Request", keys(&["accepts", "input"])),
        ("Change", keys(&["what"])),
        ("Way", keys(&["accepted", "output", "route"])),
    ];
    assert_eq!(
        found, pinned,
        "a model's required keys changed: engines already built send the old ones"
    );
}
