//! The provider a host asks.

use alloc::string::ToString;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;
use core::time::Duration;
use std::sync::Mutex;
use std::time::Instant;

use cibucan::error;
use cibucan::guatiao::Provider;
use cibucan::guatiao::library::{Object, ProviderError};
#[cfg(not(feature = "mdns"))]
use cibucan::receivers::{FindCause, FindFailure};
use cibucan::receivers::{
    Found, FoundEvents, FoundWatch, Receiver, Receivers, ReceiversInfo, Remote, RemoteEvents,
};
use cibucan_cast::channel::{CONNECTION, Channel, DISCOVERY, Error, HEARTBEAT, PLATFORM};
use cibucan_cast::coqui_sslcontext::Tls;
use cibucan_cast::message::{DeviceInfo, Reply, Request};

use crate::address::Address;
use crate::device;
use crate::record::Record;
use crate::registry::{Registry, Watcher, lock};
use crate::session::{self, Timing};

const ID: &str = "cibucan_chromecast";
const TITLE: &str = "Google Cast";

/// Sets how a [`Chromecast`] looks for devices and how long it waits for them.
#[derive(Clone)]
pub struct Builder {
    timing: Timing,
    search: bool,
    #[cfg(feature = "mdns")]
    daemon: Option<mdns_sd::ServiceDaemon>,
}

impl fmt::Debug for Builder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builder")
            .field("timing", &self.timing)
            .field("search", &self.search)
            .finish_non_exhaustive()
    }
}

impl Default for Builder {
    fn default() -> Self {
        Self {
            timing: Timing {
                answer: Duration::from_secs(5),
                ping: Duration::from_secs(5),
                silence: Duration::from_secs(15),
                give_up: Duration::from_secs(300),
            },
            search: true,
            #[cfg(feature = "mdns")]
            daemon: None,
        }
    }
}

impl Builder {
    /// How long a device has to answer a connection or a request. 5 s by default.
    pub fn answer_timeout(mut self, answer: Duration) -> Self {
        self.timing.answer = answer;
        self
    }

    /// How often a session asks whether the device is there. 5 s by default.
    pub fn ping_every(mut self, ping: Duration) -> Self {
        self.timing.ping = ping;
        self
    }

    /// How long a device may say nothing before it is taken to be away. 15 s by default.
    pub fn silence_limit(mut self, silence: Duration) -> Self {
        self.timing.silence = silence;
        self
    }

    /// How long a session tries a device that is away before it is over. 5 min by default.
    pub fn give_up_after(mut self, give_up: Duration) -> Self {
        self.timing.give_up = give_up;
        self
    }

    /// Whether the first `found` searches the network, which takes the `mdns` feature. On by default.
    pub fn search(mut self, search: bool) -> Self {
        self.search = search;
        self
    }

    /// Searches with a daemon the program runs already. Only this provider's browse is stopped, and browsing
    /// `_googlecast._tcp` a second time takes the events from whoever browsed it first: a program that browses it
    /// itself hands the records to [`Chromecast::heard`] and turns [`search`](Self::search) off.
    #[cfg(feature = "mdns")]
    #[cfg_attr(docsrs, doc(cfg(feature = "mdns")))]
    pub fn daemon(mut self, daemon: mdns_sd::ServiceDaemon) -> Self {
        self.daemon = Some(daemon);
        self
    }

    /// The provider. It opens nothing until it is asked.
    pub fn build(self) -> Chromecast {
        Chromecast {
            settings: self,
            registry: Arc::default(),
            tls: Mutex::new(None),
            #[cfg(feature = "mdns")]
            searching: Mutex::new(None),
        }
    }
}

/// Cast devices, as receivers: the provider `cibucan_chromecast`. Dropping it ends its search; sessions opened from
/// it go on until they are dropped.
#[derive(Provider)]
#[provider(Receivers, crate = ::cibucan::guatiao, id = "cibucan_chromecast", name = "Google Cast")]
pub struct Chromecast {
    settings: Builder,
    registry: Arc<Registry>,
    tls: Mutex<Option<Arc<Tls>>>,
    #[cfg(feature = "mdns")]
    searching: Mutex<Option<Option<crate::search::Search>>>,
}

impl fmt::Debug for Chromecast {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Chromecast")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl Default for Chromecast {
    fn default() -> Self {
        Builder::default().build()
    }
}

impl Drop for Chromecast {
    fn drop(&mut self) {
        #[cfg(feature = "mdns")]
        drop(lock(&self.searching).take());
        self.registry.stop();
    }
}

impl Chromecast {
    /// The settings, at their defaults.
    pub fn builder() -> Builder {
        Builder::default()
    }

    /// A device's records, from a search of the program's own. It is listed, or listed anew.
    pub fn heard(&self, record: &Record) -> Result<(), ProviderError> {
        self.registry.heard(record)
    }

    /// The records of this instance name are gone.
    pub fn lost(&self, name: &str) {
        self.registry.lost(name);
    }

    fn tls(&self) -> Result<Arc<Tls>, ProviderError> {
        let mut tls = lock(&self.tls);
        if let Some(tls) = tls.as_ref() {
            return Ok(Arc::clone(tls));
        }
        let made = Tls::builder()
            .build()
            .map_err(|_| error::internal("TLS could not be set up"))?;
        let made = Arc::new(made);
        *tls = Some(Arc::clone(&made));
        Ok(made)
    }

    #[cfg(feature = "mdns")]
    fn start_search(&self) {
        let mut searching = lock(&self.searching);
        if searching.is_some() {
            return;
        }
        if !self.settings.search {
            *searching = Some(None);
            return;
        }
        match crate::search::Search::start(&self.registry, self.settings.daemon.clone()) {
            Ok(search) => {
                *searching = Some(Some(search));
                self.registry.search(true, None);
            }
            Err(why) => {
                *searching = Some(None);
                self.registry.search(false, Some(why));
            }
        }
    }

    #[cfg(not(feature = "mdns"))]
    fn start_search(&self) {
        if self.settings.search {
            let why = FindFailure {
                why: FindCause::NotSupported,
                reason: "built without the search for devices".to_string(),
            };
            self.registry.search(false, Some(why));
        }
    }

    /// Who answers at a socket address.
    fn ask_who(&self, address: &Address) -> Result<Receiver, ProviderError> {
        let answer = self.settings.timing.answer;
        let tls = self.tls()?;
        let sockets = address.resolve(Instant::now() + answer)?;
        let mut failed = error::not_found("no device answered at that address");
        for socket in sockets {
            let deadline = Instant::now() + answer;
            match device_info(&tls, socket, deadline) {
                Ok(info) => {
                    let said = device::Said {
                        id: &info.device_id,
                        name: &info.friendly_name,
                        model: &info.device_model,
                        capabilities: info.capabilities,
                        busy_with: "",
                    };
                    return device::receiver(&said, Vec::from([address.to_string()]));
                }
                Err(Error::Message | Error::Tls) => {
                    failed = error::not_found("what answered there is not a Cast device");
                }
                Err(_) => {}
            }
        }
        Err(failed)
    }
}

fn device_info(
    tls: &Tls,
    socket: core::net::SocketAddr,
    deadline: Instant,
) -> Result<DeviceInfo, Error> {
    let mut channel = Channel::connect(tls, socket, deadline)?;
    let connect = Request::Connect.body(None);
    channel.send(CONNECTION, PLATFORM, &connect, deadline)?;
    let ask = Request::GetDeviceInfo.body(Some(1));
    channel.send(DISCOVERY, PLATFORM, &ask, deadline)?;
    loop {
        let packet = channel.receive(deadline)?;
        let Some((_, reply)) = packet.body.as_ref().and_then(Reply::read) else {
            continue;
        };
        match reply {
            Reply::DeviceInfo(info) => {
                let close = Request::Close.body(None);
                let _ = channel.send(CONNECTION, PLATFORM, &close, deadline);
                return Ok(info);
            }
            Reply::Ping => {
                let pong = Request::Pong.body(None);
                channel.send(HEARTBEAT, &packet.source, &pong, deadline)?;
            }
            Reply::Invalid => return Err(Error::Message),
            _ => {}
        }
    }
}

struct Watch(Option<Arc<Watcher>>);

impl FoundWatch for Watch {
    fn leave(&mut self) {
        if let Some(watcher) = self.0.take() {
            watcher.leave();
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        FoundWatch::leave(self);
    }
}

impl Receivers for Chromecast {
    fn describe(&self) -> Result<ReceiversInfo, ProviderError> {
        Ok(ReceiversInfo {
            id: ID.to_string(),
            title: TITLE.to_string(),
            options: None,
        })
    }

    fn found(&self) -> Result<Found, ProviderError> {
        // The first answer is the list as it stands, so the search's own changes are told after it.
        self.registry.found();
        self.start_search();
        Ok(self.registry.found())
    }

    fn watch(
        &self,
        events: Object<dyn FoundEvents>,
    ) -> Result<Object<dyn FoundWatch>, ProviderError> {
        let watcher = Watcher::new(events);
        self.registry.watch(&watcher);
        Ok(Watch(Some(watcher)).into_object())
    }

    fn add(&self, address: &str) -> Result<Receiver, ProviderError> {
        let address: Address = address.parse()?;
        let receiver = self.ask_who(&address)?;
        self.registry.added(address, receiver.clone());
        Ok(receiver)
    }

    fn open(
        &self,
        receiver: &str,
        events: Object<dyn RemoteEvents>,
    ) -> Result<Object<dyn Remote>, ProviderError> {
        if self.registry.addresses(receiver).is_empty() {
            return Err(error::not_found("no receiver with that id"));
        }
        let session = session::open(
            self.tls()?,
            Arc::clone(&self.registry),
            receiver,
            self.settings.timing,
            events,
        )?;
        Ok(session.into_object())
    }
}
