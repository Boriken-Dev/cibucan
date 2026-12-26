#![doc = include_str!("../README.md")]
#![cfg_attr(docsrs, feature(doc_cfg))]
// Off Windows nothing decodes, and what reads streams and describes pictures is only tested.
#![cfg_attr(not(windows), allow(dead_code))]

extern crate alloc;

mod bitstream;
mod describe;
mod fault;
mod packets;

#[cfg(windows)]
mod mf;
#[cfg(windows)]
use mf as system;

#[cfg(not(windows))]
mod elsewhere;
#[cfg(not(windows))]
use elsewhere as system;

use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use std::sync::OnceLock;

use cibucan::guatiao::library::{Object, ProviderError};
use cibucan::guatiao::{FromValue, Map, Provider, Schema, ToValue};
use cibucan::kinds::{Run, Signal, Step};
use cibucan::model::{Cost, Edge, Edges, Input, Limit, Need, Notice, Open, Output, need};
use cibucan::{Described, error};
use cibucan_media::formats::medium;
use cibucan_media::forms::{PACKETS, PICTURE};
use cibucan_media::{PacketDescription, surface};

use bitstream::Codec;
use fault::Fault;

/// The edge that decodes through the graphics driver, its pictures in memory.
pub const HARDWARE: &str = "decode.hardware";
/// The edge that decodes through the graphics driver, its pictures left on the device as `d3d11` surfaces.
pub const HARDWARE_D3D11: &str = "decode.hardware.d3d11";
/// The edge that decodes on the processor, its pictures in memory.
pub const SOFTWARE: &str = "decode.software";

/// How the Media Foundation engine is set up.
#[derive(Debug, Clone, PartialEq, Eq, ToValue, FromValue, Schema)]
#[map(crate = ::cibucan::guatiao)]
pub struct MfConfig {
    /// The graphics adapter to decode on, as a description of `d3d11` pictures names it
    /// ([`surface::luid`]). Absent: the one the system puts first.
    pub device: Option<String>,
    /// The pictures of one run a receiver may hold at once on the device, from 2 to 32: a run's description says it
    /// as `held`. Each is a texture as large as the picture.
    #[map(default = 10)]
    pub surfaces: u32,
    /// Has the decoder hand on each picture as soon as its order allows, at some cost in speed.
    #[map(default)]
    pub low_latency: bool,
}

impl Default for MfConfig {
    fn default() -> MfConfig {
        MfConfig {
            device: None,
            surfaces: 10,
            low_latency: false,
        }
    }
}

/// One decoder looked for on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Decoder {
    /// What it decodes, by [`codec`](cibucan_media::formats::codec)'s names: `h264`, `hevc`, `av1`.
    pub codec: String,
    /// Through the graphics driver; else on the processor.
    pub hardware: bool,
    /// The name Media Foundation gives it, when it was opened.
    pub name: Option<String>,
    /// The layouts it gives: [`layout`](cibucan_media::forms::layout).
    pub layouts: Vec<String>,
    /// Why it is not there, when it is not.
    pub why: Option<String>,
}

impl Decoder {
    fn of(
        codec: Codec,
        hardware: bool,
        name: Result<String, Fault>,
        layouts: Vec<String>,
    ) -> Decoder {
        let (name, why) = match name {
            Ok(name) => (Some(name), None),
            Err(fault) => (None, Some(fault.message().to_string())),
        };
        Decoder {
            codec: codec.name().to_string(),
            hardware,
            layouts: if name.is_some() { layouts } else { Vec::new() },
            name,
            why,
        }
    }
}

/// What was looked for, once for each step.
#[derive(Debug)]
struct Decoders {
    /// The adapter: its name, and as a description names it.
    device: Option<(String, String)>,
    found: Vec<Decoder>,
    /// Why nothing could be looked for.
    why: Option<String>,
}

impl Decoders {
    fn codecs(&self, hardware: bool) -> Vec<&str> {
        self.found
            .iter()
            .filter(|decoder| decoder.hardware == hardware && decoder.why.is_none())
            .map(|decoder| decoder.codec.as_str())
            .collect()
    }

    /// Why `codec` is not decoded, or nothing when it is.
    fn refuses(&self, codec: Codec, hardware: bool) -> Option<&str> {
        self.why.as_deref().or_else(|| {
            self.found
                .iter()
                .find(|decoder| decoder.hardware == hardware && decoder.codec == codec.name())
                .and_then(|decoder| decoder.why.as_deref())
        })
    }
}

/// Which edge a run is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    Memory,
    Surface,
    Software,
}

impl Way {
    fn of(edge: &str) -> Option<Way> {
        match edge {
            HARDWARE => Some(Way::Memory),
            HARDWARE_D3D11 => Some(Way::Surface),
            SOFTWARE => Some(Way::Software),
            _ => None,
        }
    }
}

/// The Media Foundation engine: H.264, HEVC and AV1 decoded by what this machine has.
#[derive(Debug, Default, Provider)]
#[provider(
    Step,
    crate = ::cibucan::guatiao,
    config = MfConfig,
    id = "cibucan_mf",
    name = "Media Foundation"
)]
pub struct MfStep {
    config: MfConfig,
    found: Arc<OnceLock<Decoders>>,
}

impl TryFrom<MfConfig> for MfStep {
    type Error = ProviderError;

    fn try_from(config: MfConfig) -> Result<MfStep, ProviderError> {
        if !(2..=32).contains(&config.surfaces) {
            return Err(error::bad_value("`surfaces` is from 2 to 32"));
        }
        Ok(MfStep {
            config,
            found: Arc::default(),
        })
    }
}

impl MfStep {
    /// Every decoder looked for, found or not and why: through the graphics driver and on the processor, for each
    /// codec. Looked for once, on the first question asked of the step, which waits for the drivers to answer.
    pub fn decoders(&self) -> &[Decoder] {
        &self.found().found
    }

    fn found(&self) -> &Decoders {
        self.found.get_or_init(|| system::find(&self.config))
    }

    /// The packets a run of `way` is opened on, when this machine decodes them so.
    fn input(
        &self,
        way: Way,
        input: &Described,
    ) -> Result<(Codec, PacketDescription), ProviderError> {
        if input.form != PACKETS {
            return Err(error::unsupported(&alloc::format!(
                "packets are decoded, not `{}`",
                input.form
            )));
        }
        let packets = packets_of(&input.description)?;
        let codec = Codec::of(&packets.codec).ok_or_else(|| {
            error::unsupported(&alloc::format!(
                "H.264, HEVC and AV1 are decoded here, not `{}`",
                packets.codec
            ))
        })?;
        match self.found().refuses(codec, way != Way::Software) {
            Some(why) => Err(error::unsupported(why)),
            None => Ok((codec, packets)),
        }
    }
}

fn packets_of(description: &Map) -> Result<PacketDescription, ProviderError> {
    PacketDescription::of(description)
        .ok_or_else(|| error::bad_value("the description is not one of coded packets"))
}

fn decode(name: &str, codecs: &[&str], on: Option<&str>, per_unit: f32) -> Edge {
    Edge {
        name: name.to_string(),
        takes: alloc::vec![
            Input::of(PACKETS)
                .accepting(Limit::exactly("medium", medium::PICTURE))
                .accepting(Limit::one_of("codec", codecs.iter().copied())),
        ],
        gives: alloc::vec![Output {
            on: on.map(ToString::to_string),
            ..Output::of(PICTURE).sharing()
        }],
        needs: alloc::vec![Need {
            kind: need::LIBRARY.to_string(),
            name: "Media Foundation".to_string(),
            amount: None,
            met: true,
        }],
        cost: Cost {
            per_unit,
            ..Cost::default()
        },
        streams: true,
        ..Edge::default()
    }
}

impl Step for MfStep {
    fn edges(&self) -> Result<Edges, ProviderError> {
        let found = self.found();
        let mut edges = Vec::new();
        let hardware = found.codecs(true);
        if let (Some((device, _)), false) = (&found.device, hardware.is_empty()) {
            for (name, on, cost) in [
                (HARDWARE_D3D11, Some(surface::D3D11.name), 1.0),
                (HARDWARE, None, 1.5),
            ] {
                let mut edge = decode(name, &hardware, on, cost);
                edge.needs.push(Need {
                    kind: need::DEVICE.to_string(),
                    name: device.clone(),
                    amount: None,
                    met: true,
                });
                edges.push(edge);
            }
        }
        let software = found.codecs(false);
        if !software.is_empty() {
            edges.push(decode(SOFTWARE, &software, None, 4.0));
        }
        let why = edges.is_empty().then(|| {
            found.why.clone().unwrap_or_else(|| {
                let whys: Vec<&str> = found
                    .found
                    .iter()
                    .filter_map(|decoder| decoder.why.as_deref())
                    .collect();
                whys.join("; ")
            })
        });
        Ok(Edges {
            step: "Media Foundation".to_string(),
            edges,
            why,
        })
    }

    fn open(
        &self,
        open: Open,
        signal: Object<dyn Signal>,
    ) -> Result<Object<dyn Run>, ProviderError> {
        let [edge] = &open.edges[..] else {
            return Err(error::unsupported("one edge is run at a time"));
        };
        let way =
            Way::of(edge).ok_or_else(|| error::unsupported(&alloc::format!("no edge `{edge}`")))?;
        let [input] = &open.inputs[..] else {
            return Err(error::bad_value("a decoder takes one flow"));
        };
        if let Some(limit) = open.holds.iter().flatten().next() {
            return Err(error::bad_value(&alloc::format!(
                "a decoder gives pictures as they were coded: `{}` cannot be held",
                limit.property
            )));
        }
        let (codec, packets) = self.input(way, input)?;
        system::open(&self.config, way, codec, packets, signal)
    }

    fn notices(&self) -> Result<Vec<Notice>, ProviderError> {
        Ok(alloc::vec![Notice {
            component: "windows".to_string(),
            version: Some("0.62".to_string()),
            license: Some("MIT OR Apache-2.0".to_string()),
            text: "Rust for Windows, by Microsoft.".to_string(),
        }])
    }
}
