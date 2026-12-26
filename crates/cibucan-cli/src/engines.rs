//! The engines: plugin libraries beside the program and named on the command line, loaded as a host loads them, and
//! those built in by a feature.

extern crate alloc;

use std::path::{Path, PathBuf};

use cibucan::Step;
use core::sync::atomic::{AtomicBool, Ordering};

use guatiao::library::{ImportSearch, Registry};

use crate::Failure;

/// A step offered by an engine, and where it came from.
pub struct Engine {
    pub id: String,
    pub from: String,
    pub step: Box<dyn core::ops::Deref<Target = dyn Step> + Send + Sync>,
}

/// Every engine loaded, and each library that did not load, with why. The steps are dropped before the libraries.
pub struct Loaded {
    pub engines: Vec<Engine>,
    pub refused: Vec<(PathBuf, String)>,
    _registry: Registry,
}

/// Whether a plugin's own imports are also looked for on `PATH`.
static ON_PATH: AtomicBool = AtomicBool::new(false);

/// Has a plugin's own imports also looked for on `PATH` (`--imports-on-path`).
pub fn imports_on_path(on: bool) {
    ON_PATH.store(on, Ordering::Relaxed);
}

/// The libraries beside the program whose names begin with `cibucan`, in order of name.
fn beside() -> Vec<PathBuf> {
    let Some(folder) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    else {
        return Vec::new();
    };
    let begins = format!("{}cibucan", std::env::consts::DLL_PREFIX);
    let mut found: Vec<PathBuf> = std::fs::read_dir(folder)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| {
                    path.is_file()
                        && path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| {
                                name.starts_with(&begins)
                                    && name.ends_with(std::env::consts::DLL_SUFFIX)
                            })
                })
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
}

/// Loads the libraries beside the program, then `named`, and adds those built in.
pub fn load(named: &[PathBuf]) -> Loaded {
    let mut registry = Registry::new("cibucan", env!("CARGO_PKG_VERSION"));
    if ON_PATH.load(Ordering::Relaxed) {
        registry.set_import_search(ImportSearch::Path);
    }
    let mut engines: Vec<Engine> = Vec::new();
    let mut refused = Vec::new();
    for path in beside().iter().chain(named) {
        if let Err(why) = registry.load_file(path) {
            refused.push((path.clone(), format!("{why:?}")));
            continue;
        }
        for offer in registry.offers::<dyn Step>() {
            let id = offer.id().to_string();
            if engines.iter().any(|engine| engine.id == id) {
                continue;
            }
            // A provider with a configuration is built from an empty one: each setting its default.
            let made: Result<Box<dyn core::ops::Deref<Target = dyn Step> + Send + Sync>, String> =
                if offer.builds_instances() {
                    offer
                        .instantiate(&guatiao::Value::from(guatiao::Map::new()))
                        .map(|instance| Box::new(instance) as _)
                        .map_err(|why| format!("{why:?}"))
                } else {
                    offer
                        .shared()
                        .map(|step| Box::new(step) as _)
                        .ok_or_else(|| "it offers no instance".to_string())
                };
            match made {
                Ok(step) => engines.push(Engine {
                    id,
                    from: path.display().to_string(),
                    step,
                }),
                Err(why) => {
                    refused.push((path.clone(), format!("`{id}` could not be made: {why}")))
                }
            }
        }
    }
    built_in(&mut engines);
    Loaded {
        engines,
        refused,
        _registry: registry,
    }
}

#[cfg(feature = "ffmpeg")]
fn built_in(engines: &mut Vec<Engine>) {
    if !engines.iter().any(|engine| engine.id == "cibucan_ffmpeg") {
        engines.push(Engine {
            id: "cibucan_ffmpeg".to_string(),
            from: "built in".to_string(),
            step: Box::new(alloc::sync::Arc::new(cibucan_ffmpeg::FfmpegStep::new(
                cibucan_ffmpeg::FfmpegConfig::default(),
            )) as alloc::sync::Arc<dyn Step>),
        });
    }
}

#[cfg(not(feature = "ffmpeg"))]
fn built_in(_engines: &mut Vec<Engine>) {}

/// `cibucan engines`: each engine, where from, and its edges; each library that did not load.
pub fn list(named: &[PathBuf]) -> Result<(), Failure> {
    let loaded = load(named);
    for (path, why) in &loaded.refused {
        println!("not loaded: {}: {why}", path.display());
    }
    if loaded.engines.is_empty() {
        return Err(Failure::new(
            Failure::NO_WAY,
            "no engine is loaded: put plugin libraries beside the program, or name them with --engine",
        ));
    }
    for engine in &loaded.engines {
        println!("{} ({})", engine.id, engine.from);
        match engine.step.edges() {
            Ok(edges) => {
                if let Some(why) = &edges.why {
                    println!("  can do nothing here: {why}");
                }
                for edge in &edges.edges {
                    println!("  {}", edge.name);
                }
            }
            Err(why) => println!("  did not say what it can do: {}", why.message()),
        }
    }
    Ok(())
}
