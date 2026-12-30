//! A `_googlecast._tcp` record, as whoever searched has it.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::net::{IpAddr, SocketAddr};
use core::time::Duration;

use cibucan::guatiao::library::ProviderError;
use cibucan::receivers::Receiver;

use crate::address::Address;
use crate::device;

/// The records of one device on the network. A program that searches for itself hands these to
/// [`Chromecast::heard`](crate::Chromecast::heard), and no second search is made.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Record {
    /// The instance's full name, by which [`Chromecast::lost`](crate::Chromecast::lost) takes it back.
    pub name: String,
    /// The addresses its host has.
    pub addresses: Vec<IpAddr>,
    /// The port of its service.
    pub port: u16,
    /// The pairs of its TXT record. `id`, `fn`, `md`, `ca` and `rs` are read.
    pub txt: BTreeMap<String, String>,
    /// How long it holds without being heard again. `None` holds until [`Chromecast::lost`](crate::Chromecast::lost).
    pub ttl: Option<Duration>,
}

impl Record {
    pub(crate) fn receiver(&self) -> Result<Receiver, ProviderError> {
        let value = |key: &str| self.txt.get(key).map_or("", String::as_str);
        let instance = self.name.split("._").next().unwrap_or_default();
        let name = match value("fn") {
            "" => instance,
            name => name,
        };
        let said = device::Said {
            id: value("id"),
            name,
            model: value("md"),
            capabilities: value("ca").parse().unwrap_or_default(),
            busy_with: value("rs"),
        };
        let addresses = self.sockets().iter().map(ToString::to_string).collect();
        device::receiver(&said, addresses)
    }

    /// Where to connect, IPv4 first. A link-local IPv6 address needs an interface a record does not give.
    pub(crate) fn sockets(&self) -> Vec<Address> {
        let usable = |address: &&IpAddr| match address {
            IpAddr::V4(_) => true,
            IpAddr::V6(v6) => v6.segments()[0] & 0xffc0 != 0xfe80,
        };
        let mut addresses: Vec<IpAddr> = self.addresses.iter().filter(usable).copied().collect();
        addresses.sort_by_key(|address| (address.is_ipv6(), *address));
        addresses
            .into_iter()
            .take(4)
            .map(|address| SocketAddr::new(address, self.port).into())
            .collect()
    }
}

#[cfg(feature = "mdns")]
#[cfg_attr(docsrs, doc(cfg(feature = "mdns")))]
impl From<&mdns_sd::ResolvedService> for Record {
    fn from(service: &mdns_sd::ResolvedService) -> Self {
        Self {
            name: service.fullname.clone(),
            addresses: service
                .addresses
                .iter()
                .map(mdns_sd::ScopedIp::to_ip_addr)
                .collect(),
            port: service.port,
            txt: service
                .txt_properties
                .iter()
                .map(|pair| (pair.key().to_string(), pair.val_str().to_string()))
                .collect(),
            // The daemon says when a record ran out.
            ttl: None,
        }
    }
}
