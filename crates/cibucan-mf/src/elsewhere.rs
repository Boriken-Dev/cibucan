//! The engine where there is no Media Foundation: it says so.

use alloc::string::ToString;
use alloc::vec::Vec;

use cibucan::guatiao::library::{Object, ProviderError};
use cibucan::{Run, Signal, error};
use cibucan_media::PacketDescription;

use crate::bitstream::Codec;
use crate::{Decoders, MfConfig, Way};

const WHY: &str = "Media Foundation is a component of Windows, and this is not Windows";

pub(crate) fn find(_config: &MfConfig) -> Decoders {
    Decoders {
        device: None,
        found: Vec::new(),
        why: Some(WHY.to_string()),
    }
}

pub(crate) fn open(
    _config: &MfConfig,
    _way: Way,
    _codec: Codec,
    _packets: PacketDescription,
    _signal: Object<dyn Signal>,
) -> Result<Object<dyn Run>, ProviderError> {
    Err(error::unsupported(WHY))
}
