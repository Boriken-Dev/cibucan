#![doc = include_str!("../README.md")]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![forbid(unsafe_code)]

#[macro_use]
extern crate alloc;

mod lists;
mod names;
#[cfg(test)]
mod tests;

pub use lists::{listed, manifest};
pub use names::DashOutlet;

/// The name a client is sent to first: the manifest.
pub const ENTRY: &str = "manifest.mpd";
/// The media type of a manifest.
pub const FORMAT: &str = "application/dash+xml";
/// The media types of the pieces it takes: fragmented MP4, and WebVTT text.
pub const TAKES: [&str; 3] = ["video/mp4", "audio/mp4", "text/vtt"];
