//! The search for `_googlecast._tcp` over multicast DNS.

use alloc::string::ToString;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::thread::{self, JoinHandle};

use cibucan::receivers::{FindCause, FindFailure};
use mdns_sd::{ServiceDaemon, ServiceEvent};

use crate::SERVICE;
use crate::record::Record;
use crate::registry::Registry;

/// How often the thread looks for being told to end.
const TICK: Duration = Duration::from_millis(100);

/// A browse in progress, ended when dropped.
pub(crate) struct Search {
    daemon: ServiceDaemon,
    /// Whether the daemon is ours to shut down.
    own: bool,
    quit: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn failure(reason: &str) -> FindFailure {
    FindFailure {
        why: FindCause::Other("other".into()),
        reason: reason.to_string(),
    }
}

/// What one event of the daemon's says about the devices.
fn event(registry: &Arc<Registry>, event: ServiceEvent) {
    match event {
        ServiceEvent::ServiceResolved(service) if service.is_valid() => {
            // A record that does not say who it is, is not a device to show.
            let _ = registry.heard(&Record::from(&*service));
        }
        ServiceEvent::ServiceRemoved(_, name) => registry.lost(&name),
        _ => {}
    }
}

impl Search {
    pub(crate) fn start(
        registry: &Arc<Registry>,
        daemon: Option<ServiceDaemon>,
    ) -> Result<Self, FindFailure> {
        let own = daemon.is_none();
        let daemon = match daemon {
            Some(daemon) => daemon,
            None => ServiceDaemon::new().map_err(|_| failure("multicast DNS could not start"))?,
        };
        let events = daemon
            .browse(SERVICE)
            .map_err(|_| failure("the devices could not be searched for"))?;
        let quit = Arc::new(AtomicBool::new(false));
        let thread = {
            let (registry, quit) = (Arc::clone(registry), Arc::clone(&quit));
            thread::Builder::new()
                .name("cast-search".into())
                .spawn(move || {
                    while !quit.load(Ordering::SeqCst) {
                        match events.recv_timeout(TICK) {
                            Ok(found) => event(&registry, found),
                            Err(mdns_sd::RecvTimeoutError::Timeout) => {}
                            Err(mdns_sd::RecvTimeoutError::Disconnected) => {
                                if !quit.load(Ordering::SeqCst) {
                                    let why = failure("the search ended");
                                    registry.search(false, Some(why));
                                }
                                break;
                            }
                        }
                    }
                })
                .map_err(|_| failure("no thread could be started"))?
        };
        Ok(Self {
            daemon,
            own,
            quit,
            thread: Some(thread),
        })
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::SeqCst);
        let _ = self.daemon.stop_browse(SERVICE);
        if self.own {
            let _ = self.daemon.shutdown();
        }
        if let Some(thread) = self.thread.take()
            && thread.thread().id() != thread::current().id()
        {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;
    use mdns_sd::ServiceInfo;

    use super::*;

    fn service(instance: &str, txt: &[(&str, &str)]) -> ServiceEvent {
        let info = ServiceInfo::new(
            SERVICE,
            instance,
            "cast-device.local.",
            "192.168.9.20",
            8009,
            txt,
        )
        .expect("a service");
        ServiceEvent::ServiceResolved(alloc::boxed::Box::new(info.as_resolved_service()))
    }

    #[test]
    fn a_resolved_record_is_a_device_until_it_says_goodbye() {
        let registry = Arc::new(Registry::default());
        assert!(registry.found().receivers.is_empty());
        let txt = [
            ("id", "0123456789ABCDEF0123456789ABCDEF"),
            ("fn", "Kitchen speaker"),
            ("md", "Google Home Mini"),
            ("ca", "2052"),
            ("rs", "Some music"),
        ];
        event(&registry, service("Home-Mini-0123", &txt));
        let found = registry.found();
        let receiver = &found.receivers[0];
        assert_eq!(receiver.id, "0123456789abcdef0123456789abcdef");
        assert_eq!(receiver.name, "Kitchen speaker");
        assert_eq!(receiver.model.as_deref(), Some("Google Home Mini"));
        assert_eq!(receiver.shape, Some(cibucan::receivers::Shape::Speaker));
        assert_eq!(receiver.busy_with.as_deref(), Some("Some music"));
        assert_eq!(receiver.addresses, ["192.168.9.20:8009"]);
        let formats: Vec<_> = receiver.takes.iter().map(|t| t.format.as_str()).collect();
        assert_eq!(
            formats,
            ["audio/mp4", "audio/mpeg", "audio/ogg", "audio/flac"]
        );

        event(&registry, service("Nameless", &[("fn", "No id")]));
        assert_eq!(registry.found().receivers.len(), 1);

        let name = alloc::format!("Home-Mini-0123.{SERVICE}");
        event(
            &registry,
            ServiceEvent::ServiceRemoved(SERVICE.into(), name),
        );
        assert!(registry.found().receivers.is_empty());
    }
}
