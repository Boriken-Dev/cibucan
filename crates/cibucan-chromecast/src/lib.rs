#![doc = include_str!("../README.md")]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![forbid(unsafe_code)]

extern crate alloc;

mod address;
mod device;
mod load;
mod provider;
mod record;
mod registry;
#[cfg(feature = "mdns")]
mod search;
mod session;
mod state;

pub use address::Address;
pub use provider::{Builder, Chromecast};
pub use record::Record;

#[cfg(feature = "mdns")]
#[cfg_attr(docsrs, doc(cfg(feature = "mdns")))]
pub use mdns_sd;

/// The service type Cast devices announce over multicast DNS.
pub const SERVICE: &str = "_googlecast._tcp.local.";
