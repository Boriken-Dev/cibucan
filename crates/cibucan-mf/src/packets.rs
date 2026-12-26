//! How a flow of packets is framed and what goes before it, from its description.

use alloc::format;
use alloc::string::ToString;
use alloc::sync::Arc;
use alloc::vec::Vec;

use cibucan_media::PacketDescription;
use cibucan_media::forms::framing;

use crate::bitstream::{self, Codec};
use crate::fault::Fault;

/// How the units in a packet are told apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Framing {
    /// By start codes.
    Codes,
    /// Each after its length, in so many bytes.
    Lengths(u32),
    /// By the codec's own means: AV1.
    Own,
    /// Not said: the first packet shows it, or the run cannot go on.
    Unstated,
}

/// A flow of packets as its description says it.
#[derive(Debug, Clone)]
pub(crate) struct Packets {
    pub said: Arc<PacketDescription>,
    pub framing: Framing,
    /// What its container carried apart, in the stream's own form.
    pub opening: Option<Vec<u8>>,
}

impl Packets {
    pub(crate) fn read(codec: Codec, said: PacketDescription) -> Result<Packets, Fault> {
        let setup = said.setup.as_ref().map(|setup| -> &[u8] { setup.as_ref() });
        let opening = setup
            .filter(|setup| !setup.is_empty())
            .map(|setup| {
                bitstream::opening(codec, setup).ok_or_else(|| {
                    Fault::bad_value(format!(
                        "`setup` is not {}'s: neither start codes nor what a container carries",
                        codec.spoken()
                    ))
                })
            })
            .transpose()?;
        let decided = framing::of_setup(codec.name(), setup);
        let framing = match (codec, said.framing.as_deref()) {
            (Codec::Av1, _) => Framing::Own,
            (_, Some(framing::ANNEX_B)) => Framing::Codes,
            (_, Some(framing::LENGTH)) => {
                let size = said.length_size.or(decided.and_then(|(_, size)| size));
                match size {
                    Some(size @ (1 | 2 | 4)) => Framing::Lengths(size),
                    Some(size) => {
                        return Err(Fault::bad_value(format!(
                            "`length_size` is 1, 2 or 4, not {size}"
                        )));
                    }
                    None => {
                        return Err(Fault::bad_value(
                            "packets framed by length need their `length_size` or `setup`"
                                .to_string(),
                        ));
                    }
                }
            }
            (_, Some(other)) => {
                return Err(Fault::bad_value(format!("no framing is named `{other}`")));
            }
            (_, None) => match decided {
                Some((framing::LENGTH, Some(size))) => Framing::Lengths(size),
                Some(_) => Framing::Codes,
                None => Framing::Unstated,
            },
        };
        Ok(Packets {
            said: Arc::new(said),
            framing,
            opening,
        })
    }
}

impl Framing {
    /// What a packet shows of a framing nobody stated: a start code is evidence, and nothing else is.
    pub(crate) fn of_packet(codec: Codec, packet: &[u8]) -> Result<Framing, Fault> {
        if packet.starts_with(&[0, 0, 1]) || packet.starts_with(&[0, 0, 0, 1]) {
            return Ok(Framing::Codes);
        }
        Err(Fault::bad_value(format!(
            "how these {} packets are framed is not stated (`framing` or `setup`), and they begin with no start code",
            codec.spoken()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(framing: Option<&str>, size: Option<u32>, setup: Option<&[u8]>) -> PacketDescription {
        PacketDescription {
            codec: "h264".to_string(),
            framing: framing.map(ToString::to_string),
            length_size: size,
            setup: setup.map(|setup| setup.to_vec().into()),
            ..PacketDescription::default()
        }
    }

    const AVCC: &[u8] = &[1, 77, 0, 40, 0xFD, 0xE1, 0, 2, 0x67, 5, 1, 0, 1, 0x68];

    #[test]
    fn framing_is_what_is_stated_then_what_the_setup_decides() {
        let of = |said| Packets::read(Codec::H264, said).map(|packets| packets.framing);
        assert_eq!(
            of(said(Some("annexb"), None, Some(AVCC))),
            Ok(Framing::Codes)
        );
        assert_eq!(of(said(None, None, Some(AVCC))), Ok(Framing::Lengths(2)));
        assert_eq!(
            of(said(Some("length"), Some(4), None)),
            Ok(Framing::Lengths(4))
        );
        assert_eq!(of(said(None, None, None)), Ok(Framing::Unstated));
        assert!(of(said(Some("length"), None, None)).is_err());
        assert!(of(said(Some("length"), Some(3), None)).is_err());
        assert!(of(said(Some("other"), None, None)).is_err());
        assert!(of(said(None, None, Some(&[7, 7, 7]))).is_err());
    }

    #[test]
    fn only_a_start_code_shows_a_framing_nobody_stated() {
        let of = |packet| Framing::of_packet(Codec::H264, packet);
        assert_eq!(of(&[0, 0, 0, 1, 9]), Ok(Framing::Codes));
        assert!(of(&[0, 0, 2, 1]).is_err());
    }
}
