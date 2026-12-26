//! What holds on every system: where `unsafe` may be, that nothing is kept outside a step, and what is said where
//! there is no Media Foundation.

use std::fs;
use std::path::{Path, PathBuf};

/// The files that call the system: the crate's lints deny `unsafe` in every other.
const CALLS_THE_SYSTEM: [&str; 4] = [
    "mf/gpu.rs",
    "mf/picture.rs",
    "mf/system.rs",
    "mf/transform.rs",
];

fn sources(directory: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).expect("readable").flatten() {
        let path = entry.path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|kind| kind == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn unsafe_code_stays_where_the_system_is_called_and_nothing_is_static() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut all = Vec::new();
    sources(&root, &mut all);
    assert!(all.len() > 8);
    let mut with_unsafe = Vec::new();
    for path in all {
        let name = path.strip_prefix(&root).expect("under it");
        let name = name.to_string_lossy().replace('\\', "/");
        let text = fs::read_to_string(&path).expect("readable");
        let code = || {
            text.lines()
                .map(str::trim)
                .filter(|line| !line.starts_with("//"))
        };
        if code().any(|line| line.contains("unsafe {") || line.contains("unsafe impl")) {
            with_unsafe.push(name.clone());
        }
        let kept = code().find(|line| {
            let line = line
                .trim_start_matches("pub ")
                .trim_start_matches("pub(crate) ");
            line.starts_with("static ") || line.contains("thread_local!")
        });
        assert_eq!(kept, None, "{name} keeps something outside a step");
    }
    with_unsafe.sort();
    assert_eq!(with_unsafe, CALLS_THE_SYSTEM);
}

#[cfg(not(windows))]
#[test]
fn elsewhere_it_says_what_it_would_need() {
    use cibucan::kinds::Step;

    let step = cibucan_mf::MfStep::default();
    assert!(step.decoders().is_empty());
    let edges = step.edges().expect("answers");
    assert!(edges.edges.is_empty());
    let said = edges.why.expect("a reason");
    assert!(said.contains("Media Foundation"), "{said}");
}
