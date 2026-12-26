//! What the proofs share: finding the plugin libraries cargo built beside the tests, and loading them.

use std::path::{Path, PathBuf};
extern crate alloc;

use alloc::sync::Arc;

use cibucan::Step;
use cibucan::outlet::Outlet;
use guatiao::library::Registry;

/// The profile folder (`target/debug`) the running test binary was built into.
pub fn profile_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    exe.ancestors()
        .skip(1)
        .find(|dir| dir.join("deps").is_dir() || dir.join("examples").is_dir())
        .map(Path::to_path_buf)
}

/// The library cargo built for the crate `stem` (`cibucan_test_pass`), the newest where cargo puts them.
pub fn library(stem: &str) -> Option<PathBuf> {
    let file = format!(
        "{}{stem}{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    let profile = profile_dir()?;
    let mut found: Vec<PathBuf> = [profile.join(&file), profile.join("deps").join(&file)]
        .into_iter()
        .filter(|path| path.is_file())
        .collect();
    let mut folders = vec![profile.join("build")];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => folders.push(entry.path()),
                Ok(_) if entry.file_name() == file.as_str() => found.push(entry.path()),
                _ => {}
            }
        }
    }
    found.sort_by_key(|path| {
        core::cmp::Reverse(path.metadata().and_then(|meta| meta.modified()).ok())
    });
    found.into_iter().next()
}

/// A registry holding the libraries of `stems`, loaded as a host loads them. Kept for as long as anything it offered
/// lives.
///
/// # Panics
///
/// When a library is not built beside the tests, or does not load.
pub fn load(stems: &[&str]) -> Registry {
    let mut registry = Registry::new("cibucan-proofs", "0");
    for stem in stems {
        let path = library(stem)
            .unwrap_or_else(|| panic!("{stem} is not built: build the workspace in this profile"));
        registry
            .load_file(&path)
            .unwrap_or_else(|failed| panic!("{stem} does not load: {failed:?}"));
    }
    registry
}

/// The step the provider `id` offers.
///
/// # Panics
///
/// When no such provider was loaded.
pub fn step(registry: &Registry, id: &str) -> Arc<dyn Step> {
    registry
        .offers::<dyn Step>()
        .into_iter()
        .find(|offer| offer.id() == id)
        .and_then(|offer| offer.shared())
        .unwrap_or_else(|| panic!("no step `{id}` was loaded"))
}

/// The outlet the provider `id` offers.
///
/// # Panics
///
/// When no such provider was loaded.
pub fn outlet(registry: &Registry, id: &str) -> Arc<dyn Outlet> {
    registry
        .offers::<dyn Outlet>()
        .into_iter()
        .find(|offer| offer.id() == id)
        .and_then(|offer| offer.shared())
        .unwrap_or_else(|| panic!("no outlet `{id}` was loaded"))
}
