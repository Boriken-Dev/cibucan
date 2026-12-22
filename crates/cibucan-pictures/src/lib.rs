#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

extern crate alloc;

mod codec;

pub use codec::{Decoder, ImageDecoder, decoders};

use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;

use cibucan::guatiao::library::{Object, ProviderError};
use cibucan::guatiao::{FromValue, Map, Provider, Schema, ToValue};
use cibucan::kinds::{Run, Signal, Step, moved, readiness};
use cibucan::model::{Cost, Edge, Edges, Input, Limit, Notice, Open, Output, Progress, compare};
use cibucan::unit::{Batch, Unit, unit_of_vec};
use cibucan::{BYTES, Flow, into_run};
use cibucan_media::forms::{self, PICTURE, PictureDescription, PictureLayout, layout};
use image::{DynamicImage, ImageFormat, RgbaImage};

/// The group every edge here joins: neighbours are run as one, the picture never leaving the step.
pub const GROUP: &str = "cibucan_pictures";

/// The types it writes, with the edge that writes each.
pub const WRITES: [(&str, &str); 3] = [
    ("image/jpeg", "encode_jpeg"),
    ("image/png", "encode_png"),
    ("image/webp", "encode_webp"),
];

/// How the pictures engine is set up.
#[derive(Debug, Clone, PartialEq, Eq, ToValue, FromValue, Schema)]
#[map(crate = ::cibucan::guatiao)]
pub struct PicturesConfig {
    /// The most pixels a picture may have, read or made: a picture larger is refused, never half read.
    #[map(default = 100_000_000)]
    pub max_pixels: u64,
    /// The quality a JPEG is written at when the open asks none, from 1 to 100.
    #[map(default = 85)]
    pub quality: u8,
}

impl Default for PicturesConfig {
    fn default() -> PicturesConfig {
        PicturesConfig {
            max_pixels: 100_000_000,
            quality: 85,
        }
    }
}

/// The pictures engine, a step of the core's kind.
#[derive(Debug, Provider)]
#[provider(Step, crate = ::cibucan::guatiao, config = PicturesConfig, id = "cibucan_pictures", name = "Pictures")]
pub struct PicturesStep {
    config: PicturesConfig,
    decoders: Arc<Vec<Box<dyn Decoder>>>,
}

impl TryFrom<PicturesConfig> for PicturesStep {
    type Error = ProviderError;

    fn try_from(config: PicturesConfig) -> Result<PicturesStep, ProviderError> {
        if !(1..=100).contains(&config.quality) {
            return Err(cibucan::error::bad_value("`quality` is from 1 to 100"));
        }
        Ok(PicturesStep::new(config))
    }
}

impl Default for PicturesStep {
    fn default() -> PicturesStep {
        PicturesStep::new(PicturesConfig::default())
    }
}

impl PicturesStep {
    /// The engine with `config` and every decoder of this build.
    pub fn new(config: PicturesConfig) -> PicturesStep {
        PicturesStep {
            config,
            decoders: Arc::new(decoders()),
        }
    }

    fn read_types(&self) -> Vec<String> {
        let mut types: Vec<String> = Vec::new();
        for decoder in self.decoders.iter() {
            for name in decoder.types() {
                if !types.iter().any(|have| have == name) {
                    types.push((*name).to_string());
                }
            }
        }
        types
    }
}

fn picture_in() -> Input {
    Input::of(PICTURE).accepting(Limit::exactly(forms::property::LAYOUT, layout::RGBA8))
}

fn edge(name: &str, takes: Input, gives: Output, per_unit: f32) -> Edge {
    Edge {
        name: name.to_string(),
        takes: alloc::vec![takes],
        gives: alloc::vec![gives],
        cost: Cost {
            per_unit,
            ..Cost::default()
        },
        lossy: false,
        joins: Some(GROUP.to_string()),
        ..Edge::default()
    }
}

impl Step for PicturesStep {
    fn edges(&self) -> Result<Edges, ProviderError> {
        let mut edges = alloc::vec![
            edge(
                "decode",
                Input::of(BYTES).accepting(Limit::one_of(
                    cibucan::model::bytes::TYPE,
                    self.read_types()
                )),
                Output::of(PICTURE).setting(forms::property::LAYOUT, layout::RGBA8),
                1.0,
            ),
            edge(
                "scale",
                picture_in(),
                Output::of(PICTURE)
                    .keeping(0)
                    .obeying(forms::property::WIDTH, &[compare::AT_MOST])
                    .obeying(forms::property::HEIGHT, &[compare::AT_MOST]),
                1.0,
            ),
        ];
        for (kind, name) in WRITES {
            let mut output = Output::of(BYTES)
                .keeping(0)
                .setting(cibucan::model::bytes::TYPE, kind)
                .setting(cibucan_media::forms::bytes::TOP, "image");
            if kind == "image/jpeg" {
                output = output.obeying("quality", &[compare::AT_MOST]);
            }
            let mut writes = edge(name, picture_in(), output, 1.0);
            writes.lossy = kind == "image/jpeg";
            edges.push(writes);
        }
        Ok(Edges {
            step: "Pictures (image 0.25)".to_string(),
            edges,
            why: None,
        })
    }

    fn open(
        &self,
        open: Open,
        signal: Object<dyn Signal>,
    ) -> Result<Object<dyn Run>, ProviderError> {
        let mut work = Vec::new();
        // Each edge takes from what the stage is held to the limits it obeys.
        let holds = open.holds.first().cloned().unwrap_or_default();
        for name in &open.edges {
            work.push(Work::of(name, &holds, &self.config)?);
        }
        let [input] = &open.inputs[..] else {
            return Err(cibucan::error::bad_value("a picture is made of one flow"));
        };
        let layout = match work.first() {
            Some(Work::Decode) => None,
            Some(_) => Some(
                PictureLayout::of(&input.description)
                    .map_err(|why| cibucan::error::bad_value(&why.to_string()))?,
            ),
            None => return Err(cibucan::error::bad_value("nothing to run")),
        };
        if work.iter().skip(1).any(|step| matches!(step, Work::Decode))
            || work
                .iter()
                .rev()
                .skip(1)
                .any(|step| matches!(step, Work::Encode { .. }))
        {
            return Err(cibucan::error::unsupported(
                "a picture is read first and written last",
            ));
        }
        Ok(into_run(PictureFlow {
            work,
            layout,
            decoders: Arc::clone(&self.decoders),
            max_pixels: self.config.max_pixels,
            input: Vec::new(),
            output: None,
            description: Map::new(),
            ended: false,
            done: false,
            signal,
            progress: Progress::default(),
        }))
    }

    fn notices(&self) -> Result<Vec<Notice>, ProviderError> {
        Ok(alloc::vec![Notice {
            component: "image".to_string(),
            version: Some("0.25".to_string()),
            license: Some("MIT OR Apache-2.0".to_string()),
            text: "The image crate and the codec crates it uses, by their authors.".to_string(),
        }])
    }
}

/// One edge of a run.
#[derive(Debug, Clone, PartialEq)]
enum Work {
    Decode,
    Scale {
        width: Option<u32>,
        height: Option<u32>,
    },
    Encode {
        format: ImageFormat,
        quality: u8,
    },
}

impl Work {
    fn of(name: &str, holds: &[Limit], config: &PicturesConfig) -> Result<Work, ProviderError> {
        let most = |property: &str| -> Result<Option<u32>, ProviderError> {
            let Some(limit) = holds.iter().find(|limit| limit.property == property) else {
                return Ok(None);
            };
            if limit.compare != compare::AT_MOST {
                return Err(cibucan::error::bad_value(&alloc::format!(
                    "`{property}` is held at most"
                )));
            }
            u32::from_value(&limit.value).map(Some).map_err(|_| {
                cibucan::error::bad_value(&alloc::format!("`{property}` is a whole number"))
            })
        };
        Ok(match name {
            "decode" => Work::Decode,
            "scale" => Work::Scale {
                width: most("width")?,
                height: most("height")?,
            },
            "encode_jpeg" => Work::Encode {
                format: ImageFormat::Jpeg,
                quality: most("quality")?
                    .map_or(config.quality, |quality| quality.clamp(1, 100) as u8),
            },
            "encode_png" => Work::Encode {
                format: ImageFormat::Png,
                quality: 100,
            },
            "encode_webp" => Work::Encode {
                format: ImageFormat::WebP,
                quality: 100,
            },
            other => {
                return Err(cibucan::error::unsupported(&alloc::format!(
                    "no edge `{other}`"
                )));
            }
        })
    }
}

/// A whole picture: its bytes gathered, then read, scaled and written at the end of its input.
struct PictureFlow {
    work: Vec<Work>,
    layout: Option<PictureLayout>,
    decoders: Arc<Vec<Box<dyn Decoder>>>,
    max_pixels: u64,
    input: Vec<u8>,
    output: Option<Unit>,
    description: Map,
    ended: bool,
    done: bool,
    signal: Object<dyn Signal>,
    progress: Progress,
}

impl core::fmt::Debug for PictureFlow {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PictureFlow")
            .field("work", &self.work)
            .finish_non_exhaustive()
    }
}

impl PictureFlow {
    fn picture_of(&self, unit: &Unit) -> Result<RgbaImage, ProviderError> {
        let layout = self
            .layout
            .as_ref()
            .ok_or_else(|| cibucan::error::internal("a picture flow has a layout"))?;
        let view = layout
            .view(unit)
            .map_err(|why| cibucan::error::bad_value(&why.to_string()))?
            .ok_or_else(|| cibucan::error::unsupported("a picture on a device is not read here"))?;
        let (width, height) = (view.width(), view.height());
        let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height as usize {
            pixels.extend_from_slice(
                view.row(0, y)
                    .ok_or_else(|| cibucan::error::bad_value("a short row"))?,
            );
        }
        RgbaImage::from_raw(width, height, pixels)
            .ok_or_else(|| cibucan::error::bad_value("a short picture"))
    }

    fn make(&mut self) -> Result<(), ProviderError> {
        let mut picture: Option<RgbaImage> = match &self.layout {
            Some(layout) => {
                let (width, height) = (layout.description.width, layout.description.height);
                let pixels = core::mem::take(&mut self.input);
                Some(
                    RgbaImage::from_raw(width, height, pixels)
                        .ok_or_else(|| cibucan::error::bad_value("no picture came"))?,
                )
            }
            None => None,
        };
        let mut written: Option<Vec<u8>> = None;
        let mut kind = "";
        for step in self.work.clone() {
            match step {
                Work::Decode => {
                    let decoded = codec::decode(&self.decoders, &self.input, self.max_pixels)?;
                    picture = Some(decoded);
                }
                Work::Scale { width, height } => {
                    let have = picture
                        .take()
                        .ok_or_else(|| cibucan::error::internal("nothing to scale"))?;
                    picture = Some(scale(have, width, height));
                }
                Work::Encode { format, quality } => {
                    let have = picture
                        .as_ref()
                        .ok_or_else(|| cibucan::error::internal("nothing to write"))?;
                    written = Some(codec::encode(have, format, quality)?);
                    kind = WRITES
                        .iter()
                        .find(|(_, name)| match format {
                            ImageFormat::Jpeg => *name == "encode_jpeg",
                            ImageFormat::Png => *name == "encode_png",
                            _ => *name == "encode_webp",
                        })
                        .map_or("", |(kind, _)| kind);
                }
            }
        }
        let mut description = Map::new();
        let unit = match (written, picture) {
            (Some(bytes), _) => {
                description.set(cibucan::model::bytes::TYPE, kind);
                description.set(cibucan::model::bytes::LENGTH, bytes.len() as u64);
                unit_of_vec(bytes)
            }
            (None, Some(picture)) => {
                let made = PictureDescription {
                    width: picture.width(),
                    height: picture.height(),
                    layout: layout::RGBA8.to_string(),
                    ..PictureDescription::default()
                };
                description = made.to_map();
                let mut unit = unit_of_vec(picture.into_raw());
                unit.set_stride(0, u64::from(made.width) * 4);
                unit
            }
            (None, None) => return Err(cibucan::error::internal("nothing was made")),
        };
        let mut unit = unit;
        unit.set_flags(cibucan::unit::flags::BEGINS | cibucan::unit::flags::LAST);
        self.description = description;
        self.output = Some(unit);
        Ok(())
    }
}

/// `picture` made to fit `width` and `height`, keeping its shape; as it is when it fits.
fn scale(picture: RgbaImage, width: Option<u32>, height: Option<u32>) -> RgbaImage {
    let (have_width, have_height) = picture.dimensions();
    let most_width = width.unwrap_or(have_width).max(1);
    let most_height = height.unwrap_or(have_height).max(1);
    if have_width <= most_width && have_height <= most_height {
        return picture;
    }
    DynamicImage::ImageRgba8(picture)
        .resize(
            most_width,
            most_height,
            image::imageops::FilterType::Triangle,
        )
        .into_rgba8()
}

impl Flow for PictureFlow {
    fn poll(&mut self) -> u32 {
        let mut bits = 0;
        if self.output.is_some() || self.done {
            bits |= readiness::OUTPUT;
        }
        if !self.ended {
            bits |= readiness::ROOM;
        }
        if self.done && self.output.is_none() {
            bits |= readiness::ENDED;
        }
        bits
    }

    fn offer(&mut self, _input: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError> {
        let mut count = 0;
        for at in 0..units.capacity() {
            let Some(unit) = units.take(at) else { break };
            let bytes = unit.bytes(0).ok_or_else(|| {
                cibucan::error::unsupported("a picture's bytes are read from memory")
            })?;
            if self.input.len() as u64 + bytes.len() as u64 > self.max_pixels.saturating_mul(4) {
                return Err(cibucan::error::bad_value(
                    "the picture is larger than this engine reads",
                ));
            }
            if self.layout.is_some() {
                // A picture already read is one unit: kept as its rows, without padding.
                let picture = self.picture_of(&unit)?;
                self.input = picture.into_raw();
            } else {
                self.input.extend_from_slice(bytes);
            }
            count += 1;
        }
        self.progress.taken += count;
        Ok(count)
    }

    fn pull(&mut self, _output: u32, units: &mut Batch<'_>) -> Result<u64, ProviderError> {
        let mut count = 0;
        if let Some(unit) = self.output.take() {
            match units.put(unit) {
                Ok(()) => count = 1,
                Err(unit) => self.output = Some(unit),
            }
        }
        self.progress.given += count;
        let mut answer = count;
        if count > 0 {
            answer |= moved::CHANGED;
        }
        if self.done && self.output.is_none() {
            answer |= moved::ENDED;
        }
        Ok(answer)
    }

    fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
        if self.ended {
            return Ok(());
        }
        self.ended = true;
        let made = self.make();
        self.done = true;
        self.input = Vec::new();
        self.signal.wake();
        made
    }

    fn outputs(&mut self) -> u32 {
        1
    }

    fn describe(&mut self, output: u32) -> Result<Map, ProviderError> {
        match output {
            0 => Ok(self.description.clone()),
            _ => Err(cibucan::error::not_found("a picture run has one output")),
        }
    }

    fn progress(&mut self) -> Progress {
        self.progress.clone()
    }

    fn cancel(&mut self) {
        self.output = None;
        self.input = Vec::new();
        self.done = true;
    }
}

#[cfg(test)]
mod tests;
