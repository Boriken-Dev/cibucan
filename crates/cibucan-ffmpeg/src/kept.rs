//! Answers kept for as long as their holder lives, each made once: two who ask for one at the same time wait for the
//! same making, and who asks for another does not wait for it.

use alloc::sync::Arc;
use core::hash::Hash;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

type Cells<K, V> = HashMap<K, Arc<OnceLock<V>>>;

#[derive(Debug)]
pub(crate) struct Kept<K, V>(Mutex<Cells<K, V>>);

impl<K, V> Default for Kept<K, V> {
    fn default() -> Self {
        Kept(Mutex::new(HashMap::new()))
    }
}

impl<K: Eq + Hash + Clone, V: Clone> Kept<K, V> {
    fn cells(&self) -> MutexGuard<'_, Cells<K, V>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The answer for `key`, made by `make` when nobody has it yet.
    pub(crate) fn get_or(&self, key: &K, make: impl FnOnce() -> V) -> V {
        let cell = Arc::clone(self.cells().entry(key.clone()).or_default());
        // The map is not held while the answer is made.
        cell.get_or_init(make).clone()
    }

    /// [`Kept::get_or`], where an answer that is `passing` goes to those who waited for it and is not kept.
    #[cfg_attr(not(feature = "library"), allow(dead_code))]
    pub(crate) fn get_unless(
        &self,
        key: &K,
        make: impl FnOnce() -> V,
        passing: impl FnOnce(&V) -> bool,
    ) -> V {
        let cell = Arc::clone(self.cells().entry(key.clone()).or_default());
        let answer = cell.get_or_init(make).clone();
        if passing(&answer) {
            let mut cells = self.cells();
            // Another may have begun to make it anew already: theirs stays.
            if cells.get(key).is_some_and(|now| Arc::ptr_eq(now, &cell)) {
                cells.remove(key);
            }
        }
        answer
    }

    /// The answer for `key`, when it is there already.
    #[cfg_attr(not(feature = "library"), allow(dead_code))]
    pub(crate) fn peek(&self, key: &K) -> Option<V> {
        self.cells().get(key).and_then(|cell| cell.get().cloned())
    }

    /// Lets the answer for `key` go: the next to ask makes it anew.
    pub(crate) fn forget(&self, key: &K) {
        self.cells().remove(key);
    }
}

#[cfg(test)]
mod tests {
    use core::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    #[test]
    fn two_who_ask_at_once_cause_one_making_and_another_key_does_not_wait_for_it() {
        cibucan::testing::within(60, || {
            let kept = Kept::<u8, u8>::default();
            let made = AtomicU32::new(0);
            let (started, starts) = std::sync::mpsc::channel();
            let (go, gone) = std::sync::mpsc::channel::<()>();
            let gone = Mutex::new(gone);
            std::thread::scope(|scope| {
                let slow = || {
                    kept.get_or(&1, || {
                        made.fetch_add(1, Ordering::SeqCst);
                        started.send(()).expect("told");
                        let _ = gone.lock().expect("waits").recv();
                        7
                    })
                };
                let first = scope.spawn(slow);
                starts.recv().expect("the first is making it");
                let second = scope.spawn(|| kept.get_or(&1, || 9));
                // Another key is answered while the first is still being made.
                assert_eq!(kept.get_or(&2, || 3), 3);
                assert_eq!(kept.peek(&1), None);
                drop(go);
                assert_eq!((first.join().ok(), second.join().ok()), (Some(7), Some(7)));
            });
            assert_eq!(made.load(Ordering::SeqCst), 1);
            kept.forget(&1);
            assert_eq!(kept.get_or(&1, || 8), 8);
            assert_eq!(kept.get_unless(&3, || 1, |_| true), 1);
            assert_eq!(
                (kept.peek(&3), kept.get_unless(&3, || 2, |_| false)),
                (None, 2)
            );
            assert_eq!(kept.peek(&3), Some(2));
        });
    }
}
