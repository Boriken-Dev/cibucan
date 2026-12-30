//! `still.image/jpeg`: one picture of a video as a JPEG, the first from a time on that is not blank.

use alloc::vec::Vec;

use cibucan::guatiao::library::ProviderError;
use cibucan::guatiao::{FromValue, Map};
use cibucan::model::Open;
use cibucan::unit::{Unit, flags, unit_of_vec};
use cibucan_media::forms::{PictureDescription, layout};
use ffmpeg::{Packet, Rational, Rescale, codec, encoder, format, frame};
use ffmpeg_next as ffmpeg;

use super::colour::Colour;
use super::parts::{Part, failed, picture_graph_of, rational_of};
use crate::raw;

/// What the edge's name begins with; what it writes follows.
pub(crate) const EDGE: &str = "still.";
/// What it writes.
pub(crate) const JPEG: &str = "image/jpeg";
/// How far past the time asked it looks, in milliseconds, when the run says nothing.
const LOOK_MS: u64 = 10_000;
/// The quality of the JPEG as FFmpeg counts it, 2 the best and 31 the worst.
const QUALITY: i32 = 4;
/// FFmpeg's `FF_QP2LAMBDA`: its unit of a set quality.
const LAMBDA: i32 = 118;
/// Squares a picture is looked at in, to a side: noise evens out within one.
const SQUARES: usize = 32;
/// How far the light, or one of the colours, of the squares may lie apart in a blank picture, of 255.
const BLANK: u8 = 16;
/// From how far apart on a picture is clear: one between may be the beginning of a fade in, which is followed.
const CLEAR: u8 = 64;
/// How long a faint picture is held for a clearer one, in milliseconds, anew with each that is: a dark scene stays as it
/// is, and a fade in grows.
const GROWS_MS: i64 = 400;
/// Of a hundred squares, how many at each end do not count: a speck or a station's mark.
const APART: usize = 1;
const MILLISECONDS: Rational = Rational(1, 1000);

/// Which picture is wanted, counted from the first the input shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Wanted {
    after_ms: i64,
    until_ms: i64,
}

impl Wanted {
    /// The options `after_ms` and `look_ms` of `open`.
    pub(super) fn of(open: &Open) -> Result<Wanted, ProviderError> {
        let number = |name: &str, usual: u64| match open.options.get(name) {
            None => Ok(usual),
            Some(value) => u64::from_value(value).map_err(|_| {
                cibucan::error::bad_value(&alloc::format!("`{name}` is a number of milliseconds"))
            }),
        };
        let after = number("after_ms", 0)?;
        let until = after.saturating_add(number("look_ms", LOOK_MS)?);
        Ok(Wanted {
            after_ms: i64::try_from(after).unwrap_or(i64::MAX),
            until_ms: i64::try_from(until).unwrap_or(i64::MAX),
        })
    }
}

/// Pictures in, one JPEG out. The pictures are `yuv420p`, as `filter.picture` makes them: small ones, since every
/// one from the time asked on is looked at.
pub(super) struct Still {
    wanted: Wanted,
    input: Option<PictureDescription>,
    /// When the first picture is shown.
    first: Option<i64>,
    /// What is given when none that is not blank comes: the first from the time asked on, else the last before it.
    kept: Option<Unit>,
    /// Whether `kept` is from the time asked on.
    reached: bool,
    /// The clearest of the faint pictures so far.
    faint: Option<Faint>,
    made: Option<Unit>,
    chosen: bool,
}

struct Faint {
    unit: Unit,
    apart: u8,
    at_ms: i64,
}

impl Still {
    pub(super) fn new(wanted: Wanted) -> Still {
        Still {
            wanted,
            input: None,
            first: None,
            kept: None,
            reached: false,
            faint: None,
            made: None,
            chosen: false,
        }
    }

    /// The picture to give when no better one comes.
    fn held(&mut self) -> Option<Unit> {
        self.faint
            .take()
            .map(|faint| faint.unit)
            .or_else(|| self.kept.take())
    }

    fn choose(&mut self, unit: Unit) -> Result<(), ProviderError> {
        let input = self
            .input
            .as_ref()
            .ok_or_else(|| cibucan::error::internal("a picture without a description"))?;
        self.made = Some(unit_of_jpeg(jpeg(unit, input)?));
        self.chosen = true;
        self.kept = None;
        self.faint = None;
        Ok(())
    }
}

fn unit_of_jpeg(bytes: Vec<u8>) -> Unit {
    let mut unit = unit_of_vec(bytes);
    unit.set_flags(flags::BEGINS | flags::LAST);
    unit
}

fn base_of(picture: &PictureDescription) -> Rational {
    picture
        .time_base
        .map_or(Rational(1, 1_000_000), rational_of)
}

/// `unit` as a JPEG: square pixels, full range, and the matrix every reader of a JPEG takes it to have.
fn jpeg(unit: Unit, input: &PictureDescription) -> Result<Vec<u8>, ProviderError> {
    let mut shown = raw::picture_of(unit, format::Pixel::YUV420P, input.width, input.height)
        .ok_or_else(|| cibucan::error::unsupported("a picture that is not in memory"))?;
    Colour::of(input).onto(&mut shown);
    if let Some(aspect) = &input.pixel_aspect {
        raw::set_frame_pixel_aspect(&mut shown, (aspect.width, aspect.height));
    }
    let wrong = |why| failed("a still", why);
    let spec = "scale=trunc(iw*sar/2)*2:ih:out_range=pc:out_color_matrix=bt601,setsar=1,\
                format=yuvj420p";
    let mut graph = picture_graph_of(&shown, base_of(input), spec).map_err(wrong)?;
    let no_way = || cibucan::error::internal("the filters have no way through");
    let mut source = graph.get("in").ok_or_else(no_way)?;
    source.source().add(&shown).map_err(wrong)?;
    source.source().flush().map_err(wrong)?;
    let mut ready = frame::Video::empty();
    let mut sink = graph.get("out").ok_or_else(no_way)?;
    raw::next_frame(&mut sink.sink(), &mut ready).map_err(wrong)?;

    let codec = encoder::find(codec::Id::MJPEG)
        .ok_or_else(|| cibucan::error::unsupported("these libraries write no JPEG"))?;
    let mut made = codec::context::Context::new_with_codec(codec)
        .encoder()
        .video()
        .map_err(wrong)?;
    made.set_width(ready.width());
    made.set_height(ready.height());
    made.set_format(ready.format());
    made.set_color_range(ffmpeg::color::Range::JPEG);
    made.set_time_base(Rational(1, 25));
    made.set_flags(codec::flag::Flags::QSCALE);
    made.set_global_quality(QUALITY * LAMBDA);
    made.set_qmin(QUALITY);
    made.set_qmax(QUALITY);
    let mut open = made.open_as(codec).map_err(wrong)?;
    ready.set_pts(Some(0));
    open.send_frame(&ready).map_err(wrong)?;
    open.send_eof().map_err(wrong)?;
    let mut packet = Packet::empty();
    open.receive_packet(&mut packet).map_err(wrong)?;
    let bytes = packet.data().unwrap_or_default();
    if bytes.is_empty() {
        return Err(cibucan::error::internal("the encoder gave no JPEG"));
    }
    Ok(bytes.to_vec())
}

/// How far the light, or the colour that does most, lies apart over a picture: its middle, since black bars lie at its
/// edges. Under [`BLANK`] it is nearly one colour, whichever; a dark scene has light in it and is not. The most there
/// is for one that cannot be looked at.
fn apart(unit: &Unit, picture: &PictureDescription) -> u8 {
    let (width, height) = (picture.width as usize, picture.height as usize);
    let sides = [
        (width, height),
        (width.div_ceil(2), height.div_ceil(2)),
        (width.div_ceil(2), height.div_ceil(2)),
    ];
    let of = |(plane, &(width, height)): (usize, &(usize, usize))| {
        let bytes = unit.bytes(plane)?;
        let stride = unit
            .parts()
            .get(plane)
            .map_or(width, |part| part.stride as usize);
        spread(bytes, stride, width, height)
    };
    let planes = sides.iter().enumerate().map(of);
    planes
        .map(|spread| spread.unwrap_or(u8::MAX))
        .max()
        .unwrap_or(u8::MAX)
}

/// How far apart the squares of the middle of a plane lie.
fn spread(bytes: &[u8], stride: usize, width: usize, height: usize) -> Option<u8> {
    let (left, top) = (width * 3 / 20, height * 3 / 20);
    let (across, down) = (width - 2 * left, height - 2 * top);
    let (columns, rows) = (across.min(SQUARES), down.min(SQUARES));
    let mut squares = Vec::with_capacity(columns * rows);
    for row in 0..rows {
        let lines = top + down * row / rows..top + down * (row + 1) / rows;
        for column in 0..columns {
            let from = left + across * column / columns;
            let to = left + across * (column + 1) / columns;
            let mut sum = 0u32;
            for line in lines.clone() {
                let part = bytes.get(line * stride + from..line * stride + to)?;
                sum += part.iter().map(|sample| u32::from(*sample)).sum::<u32>();
            }
            let samples = (lines.len() * (to - from)) as u32;
            squares.push((sum / samples.max(1)) as u8);
        }
    }
    squares.sort_unstable();
    let apart = squares.len() * APART / 100;
    let (least, most) = (
        squares.get(apart)?,
        squares.get(squares.len().checked_sub(1 + apart)?)?,
    );
    Some(most - least)
}

impl Part for Still {
    fn described(&mut self, _input: u32, description: &Map) -> Result<(), ProviderError> {
        let picture = PictureDescription::of(description)
            .ok_or_else(|| cibucan::error::bad_value("a still is made of pictures"))?;
        if picture.layout != layout::YUV420P {
            return Err(cibucan::error::unsupported(&alloc::format!(
                "a still is made of `yuv420p`, not `{}`: hold `filter.picture` to it",
                picture.layout
            )));
        }
        // One held from before is of the description before.
        if !self.chosen
            && self.reached
            && let Some(kept) = self.held()
        {
            self.choose(kept)?;
        }
        self.kept = None;
        self.input = Some(picture);
        Ok(())
    }

    fn put(&mut self, _input: u32, unit: Unit) -> Result<Option<Unit>, ProviderError> {
        let Some(picture) = self.input.as_ref().filter(|_| !self.chosen) else {
            // What follows is not taken: nothing more is read or decoded for it.
            return Ok(Some(unit));
        };
        let first = *self.first.get_or_insert(unit.start());
        let at = (unit.start() - first).rescale(base_of(picture), MILLISECONDS);
        if at < self.wanted.after_ms {
            self.kept = Some(unit);
            return Ok(None);
        }
        let apart = apart(&unit, picture);
        let grown = |faint: &Faint| at - faint.at_ms > GROWS_MS;
        if self.reached
            && (at > self.wanted.until_ms || self.faint.as_ref().is_some_and(grown))
            && let Some(held) = self.held()
        {
            self.choose(held)?;
            return Ok(None);
        }
        if at > self.wanted.until_ms || apart >= CLEAR {
            self.choose(unit)?;
            return Ok(None);
        }
        self.reached = true;
        let most = self.faint.as_ref().map_or(BLANK - 1, |faint| faint.apart);
        if apart > most {
            self.faint = Some(Faint {
                unit,
                apart,
                at_ms: at,
            });
        } else if self.faint.is_none() && self.kept.is_none() {
            self.kept = Some(unit);
        }
        Ok(None)
    }

    fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
        if self.chosen {
            return Ok(());
        }
        match self.held() {
            Some(kept) => self.choose(kept),
            None => Err(cibucan::error::not_found("no picture came")),
        }
    }

    fn take(&mut self, _output: u32) -> Result<Option<Unit>, ProviderError> {
        Ok(self.made.take())
    }

    fn ended(&self, _output: u32) -> bool {
        self.chosen && self.made.is_none()
    }

    fn describe(&self, _output: u32) -> Option<Map> {
        let mut description = Map::new();
        description.set(cibucan::model::bytes::TYPE, JPEG);
        self.chosen.then_some(description)
    }
}
