#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod channel;
pub mod message;

pub use channel::{Channel, Error, Packet};
pub use coqui_sslcontext;
