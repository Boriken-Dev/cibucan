//! What each thread of the engine is doing, kept only when `CIBUCAN_FFMPEG_WATCH` names a number of seconds: a thread
//! then says it on standard error that often, so a run that stops shows where (the proof of which candidate, the part
//! of which run, on the thread of which test). Off, it costs one load of a flag.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use core::sync::atomic::{AtomicU64, Ordering};
use core::time::Duration;
use std::sync::{Mutex, OnceLock, PoisonError};

/// What is being done, by the number of its doing: the thread's name and what.
static DOING: Mutex<BTreeMap<u64, (String, String)>> = Mutex::new(BTreeMap::new());
static NEXT: AtomicU64 = AtomicU64::new(0);

fn every() -> Option<Duration> {
    static EVERY: OnceLock<Option<Duration>> = OnceLock::new();
    *EVERY.get_or_init(|| {
        let seconds: u64 = std::env::var("CIBUCAN_FFMPEG_WATCH").ok()?.parse().ok()?;
        let every = Duration::from_secs(seconds.max(1));
        let _ = std::thread::Builder::new()
            .name("cibucan FFmpeg watch".to_string())
            .spawn(move || {
                loop {
                    std::thread::park_timeout(every);
                    let doing = DOING.lock().unwrap_or_else(PoisonError::into_inner);
                    for (thread, what) in doing.values() {
                        eprintln!("watch: {thread}: {what}");
                    }
                }
            });
        Some(every)
    })
}

/// One thing being done, until dropped.
#[derive(Debug)]
pub struct Doing(Option<u64>);

/// Says that this thread does `what` until the answer is dropped.
pub fn doing(what: impl FnOnce() -> String) -> Doing {
    if every().is_none() {
        return Doing(None);
    }
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let current = std::thread::current();
    let thread = current
        .name()
        .map_or_else(|| format!("{:?}", current.id()), ToString::to_string);
    DOING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(number, (thread, what()));
    Doing(Some(number))
}

impl Doing {
    /// Says that this thread now does `what`.
    pub fn set(&self, what: impl FnOnce() -> String) {
        if let Some(number) = self.0
            && let Some(entry) = DOING
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_mut(&number)
        {
            entry.1 = what();
        }
    }
}

impl Drop for Doing {
    fn drop(&mut self) {
        if let Some(number) = self.0 {
            DOING
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&number);
        }
    }
}
