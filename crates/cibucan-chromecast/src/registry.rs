//! The devices known now, and who is told when that changes.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError, TryLockError};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use cibucan::guatiao::library::{Object, ProviderError};
use cibucan::receivers::{FindFailure, Found, FoundEvents, Receiver};

use crate::address::Address;
use crate::record::Record;

/// The most devices kept from records: anybody on the network can announce any number.
const HEARD_MOST: usize = 256;
/// The most instance names kept for one id.
const NAMES_MOST: usize = 8;

pub(crate) fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One watch of a host's.
pub(crate) struct Watcher {
    events: Mutex<Option<Object<dyn FoundEvents>>>,
    left: AtomicBool,
}

impl Watcher {
    pub(crate) fn new(events: Object<dyn FoundEvents>) -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::new(Some(events)),
            left: AtomicBool::new(false),
        })
    }

    /// No call begins after this returns. It may be called from inside `changed`.
    pub(crate) fn leave(&self) {
        self.left.store(true, Ordering::SeqCst);
        match self.events.try_lock() {
            Ok(mut events) => drop(events.take()),
            Err(TryLockError::Poisoned(poisoned)) => drop(poisoned.into_inner().take()),
            // A call is running: whoever makes it drops the object after it.
            Err(TryLockError::WouldBlock) => {}
        }
    }

    fn tell(&self, found: Found) {
        let mut events = lock(&self.events);
        if !self.left.load(Ordering::SeqCst)
            && let Some(events) = events.as_mut()
        {
            let _ = events.changed(found);
        }
        if self.left.load(Ordering::SeqCst) {
            drop(events.take());
        }
    }
}

struct Heard {
    receiver: Receiver,
    addresses: Vec<Address>,
    until: Option<Instant>,
}

#[derive(Default)]
struct Entry {
    /// What a typed address answered, and the address.
    added: Vec<(Address, Receiver)>,
    /// What the records of each instance name say.
    heard: BTreeMap<String, Heard>,
}

impl Entry {
    fn receiver(&self) -> Option<Receiver> {
        let heard = self.heard.values().next().map(|heard| &heard.receiver);
        let mut receiver = heard
            .or_else(|| self.added.first().map(|(_, receiver)| receiver))?
            .clone();
        receiver.addresses = self.addresses().iter().map(ToString::to_string).collect();
        Some(receiver)
    }

    /// Where it was heard of, then where it was added.
    fn addresses(&self) -> Vec<Address> {
        let mut addresses: Vec<Address> = Vec::new();
        let heard = self.heard.values().flat_map(|heard| &heard.addresses);
        for address in heard.chain(self.added.iter().map(|(address, _)| address)) {
            if !addresses.contains(address) {
                addresses.push(address.clone());
            }
        }
        addresses
    }
}

#[derive(Default)]
struct List {
    entries: BTreeMap<String, Entry>,
    watchers: Vec<Weak<Watcher>>,
    started: bool,
    looking: bool,
    why: Option<FindFailure>,
    told: Found,
    telling: bool,
    changed: bool,
    quit: bool,
}

impl List {
    fn found(&self) -> Found {
        Found {
            receivers: self.entries.values().filter_map(Entry::receiver).collect(),
            looking: self.looking,
            why: self.why.clone(),
        }
    }

    /// Drops what ran out, and says when the next one does.
    fn expire(&mut self, now: Instant) -> Option<Instant> {
        for entry in self.entries.values_mut() {
            entry
                .heard
                .retain(|_, heard| heard.until.is_none_or(|until| until > now));
        }
        self.prune();
        self.entries
            .values()
            .flat_map(|entry| entry.heard.values())
            .filter_map(|heard| heard.until)
            .min()
    }

    fn prune(&mut self) {
        self.entries
            .retain(|_, entry| !entry.added.is_empty() || !entry.heard.is_empty());
    }
}

#[derive(Default)]
pub(crate) struct Registry {
    list: Mutex<List>,
    wake: Condvar,
    expiry: Mutex<Option<JoinHandle<()>>>,
}

impl Registry {
    /// The list now, once somebody asked: nothing is told before that.
    pub(crate) fn found(&self) -> Found {
        let mut list = lock(&self.list);
        list.expire(Instant::now());
        if !list.started {
            list.started = true;
            list.told = list.found();
        }
        list.found()
    }

    /// Whether a search runs, and why none does.
    pub(crate) fn search(&self, looking: bool, why: Option<FindFailure>) {
        self.change(|list| {
            list.looking = looking;
            list.why = why;
        });
    }

    pub(crate) fn watch(&self, watcher: &Arc<Watcher>) {
        lock(&self.list).watchers.push(Arc::downgrade(watcher));
    }

    /// A record of a device. One that does not say who it is, is passed over.
    pub(crate) fn heard(self: &Arc<Self>, record: &Record) -> Result<(), ProviderError> {
        let receiver = record.receiver()?;
        let heard = Heard {
            addresses: record.sockets(),
            until: record.ttl.map(|ttl| Instant::now() + ttl),
            receiver,
        };
        if heard.until.is_some() {
            self.start_expiry()?;
        }
        self.change(|list| {
            // The same name under another id is another device in its place.
            for entry in list.entries.values_mut() {
                entry.heard.remove(&record.name);
            }
            list.prune();
            let id = heard.receiver.id.clone();
            let known = list.entries.get(&id);
            let full = match known.filter(|entry| !entry.heard.is_empty()) {
                Some(entry) => entry.heard.len() >= NAMES_MOST,
                None => {
                    let devices = list.entries.values().filter(|e| !e.heard.is_empty());
                    devices.count() >= HEARD_MOST
                }
            };
            if !full {
                let entry = list.entries.entry(id).or_default();
                entry.heard.insert(record.name.clone(), heard);
            }
        });
        self.wake.notify_all();
        Ok(())
    }

    /// The device of this instance name said goodbye.
    pub(crate) fn lost(&self, name: &str) {
        self.change(|list| {
            for entry in list.entries.values_mut() {
                entry.heard.remove(name);
            }
            list.prune();
        });
    }

    /// What a device at a typed address answered.
    pub(crate) fn added(&self, address: Address, receiver: Receiver) {
        self.change(|list| {
            // An address belongs to the device that answered it last.
            for entry in list.entries.values_mut() {
                entry.added.retain(|(known, _)| known != &address);
            }
            let entry = list.entries.entry(receiver.id.clone()).or_default();
            entry.added.push((address, receiver));
            list.prune();
        });
    }

    /// Where to reach the device with this id; empty when it is not known.
    pub(crate) fn addresses(&self, id: &str) -> Vec<Address> {
        let mut list = lock(&self.list);
        list.expire(Instant::now());
        list.entries.get(id).map_or_else(Vec::new, Entry::addresses)
    }

    /// Makes a change and tells the watches, one caller at a time, so lists arrive in order and a watch may call back.
    fn change(&self, change: impl FnOnce(&mut List)) {
        let mut list = lock(&self.list);
        change(&mut list);
        list.changed = true;
        if list.telling {
            return;
        }
        list.telling = true;
        while list.changed {
            list.changed = false;
            let found = list.found();
            if !list.started || found == list.told {
                continue;
            }
            list.told = found.clone();
            list.watchers.retain(|watcher| watcher.strong_count() > 0);
            let watchers: Vec<_> = list.watchers.iter().filter_map(Weak::upgrade).collect();
            drop(list);
            for watcher in watchers {
                watcher.tell(found.clone());
            }
            list = lock(&self.list);
        }
        list.telling = false;
    }

    fn start_expiry(self: &Arc<Self>) -> Result<(), ProviderError> {
        let mut expiry = lock(&self.expiry);
        if expiry.is_some() {
            return Ok(());
        }
        let registry = Arc::clone(self);
        let thread = thread::Builder::new()
            .name("cast-expiry".into())
            .spawn(move || registry.run_expiry())
            .map_err(|_| cibucan::error::internal("no thread could be started"))?;
        *expiry = Some(thread);
        Ok(())
    }

    fn run_expiry(&self) {
        let mut list = lock(&self.list);
        while !list.quit {
            let now = Instant::now();
            let next = list.expire(now);
            if list.started && list.found() != list.told {
                drop(list);
                self.change(|_| {});
                list = lock(&self.list);
                continue;
            }
            list = match next {
                Some(next) => {
                    self.wake
                        .wait_timeout(list, next.saturating_duration_since(now))
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => self.wake.wait(list).unwrap_or_else(PoisonError::into_inner),
            };
        }
    }

    /// Ends the thread and lets every watch go.
    pub(crate) fn stop(&self) {
        let mut list = lock(&self.list);
        list.quit = true;
        list.watchers.clear();
        drop(list);
        self.wake.notify_all();
        let thread = lock(&self.expiry).take();
        if let Some(thread) = thread
            && thread.thread().id() != thread::current().id()
        {
            let _ = thread.join();
        }
    }
}
