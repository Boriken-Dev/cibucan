//! The edge `cues`: a subtitle track's packets read by FFmpeg's decoders into screens ([`cibucan_media::cues`]), and
//! what a split does to give one such track alone. It never fails a run over what a packet holds: a packet that
//! cannot be read is passed over, counted, and the next screen says [`GAP`](cibucan::unit::flags::GAP).

mod ass;
mod guard;
mod screen;

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use cibucan::guatiao::library::ProviderError;
use cibucan::guatiao::{Bytes, Map};
use cibucan::model::{Edge, Input, Limit, Output};
use cibucan::unit::{Unit, flags, unit_of_vec};
use cibucan_media::cues::{CueCanvas, CueDescription, CuePicture, content};
use cibucan_media::forms::{CUES, PACKETS};
use cibucan_media::{PacketDescription, TimeBase};
use ffmpeg_next as ffmpeg;

use ffmpeg::format::stream::{Disposition, Stream};
use ffmpeg::{Dictionary, media};

use super::parts::{Part, Telling};
use crate::library::told;
use crate::raw::subtitles::{self as libraries, Bitmap, Decoded, Decoder, Rect, SIDE};
use crate::raw::{self, IoInput};

/// The codecs of text read, where the build decodes them.
const TEXT: [&str; 5] = ["subrip", "ass", "ssa", "mov_text", "webvtt"];
/// The codecs of pictures read, where the build decodes them and writes PNG.
const PICTURES: [&str; 3] = ["hdmv_pgs_subtitle", "dvd_subtitle", "dvb_subtitle"];
/// Screens a part holds before it takes no more packets.
const ROOM: usize = 8;
/// The most bytes of one packet, and of a track's setup.
const PACKET: usize = 16 * 1024 * 1024;
const SETUP: usize = 1024 * 1024;
/// The most pictures of one screen.
const PICTURES_AT_ONCE: usize = 64;
/// The canvas of a track that says none: ETSI EN 300 743's, and a PAL disc's.
const CANVAS: (u32, u32) = (720, 576);

/// The edge, where the build reads any of the codecs.
pub(super) fn edge() -> Option<Edge> {
    super::started().ok()?;
    let pictures = libraries::writes_png();
    let codecs: Vec<&str> = TEXT
        .into_iter()
        .chain(PICTURES.into_iter().filter(|_| pictures))
        .filter(|codec| libraries::decodes(codec))
        .collect();
    (!codecs.is_empty()).then(|| {
        super::edge(
            "cues",
            alloc::vec![
                Input::of(PACKETS)
                    .accepting(Limit::exactly("medium", "text"))
                    .accepting(Limit::one_of("codec", codecs))
            ],
            alloc::vec![Output::of(CUES).sharing()],
            0.1,
            true,
        )
    })
}

/// Opens a split's input for its subtitle track `number` alone, counted from 0 among them: the container's reader
/// passes over the other tracks, and no picture is decoded to learn what the head already says.
pub(super) fn alone(
    reader: Box<dyn std::io::Read + Send>,
    options: Dictionary,
    number: u32,
) -> Result<(IoInput, Vec<usize>), String> {
    fn head_says_too_little(name: &[u8]) -> bool {
        !(name.starts_with(b"matroska") || name.starts_with(b"mov"))
    }
    let mut input = raw::input_looked_at(reader, options, head_says_too_little)
        .map_err(|why| format!("the container could not be read: {why}"))?;
    let track = input
        .streams()
        .filter(|stream| stream.parameters().medium() == media::Type::Subtitle)
        .nth(number as usize)
        .map(|stream| stream.index())
        .ok_or_else(|| format!("the input has no text track {number}"))?;
    libraries::only(&mut input, track);
    Ok((input, alloc::vec![track]))
}

/// What the container says of a track of subtitles, into its description.
pub(super) fn said_of_track(stream: &Stream<'_>, packets: &mut PacketDescription) {
    if stream.parameters().medium() != media::Type::Subtitle {
        return;
    }
    let marked = |mark: Disposition| stream.disposition().contains(mark).then_some(true);
    packets.title = stream.metadata().get("title").map(str::to_string);
    packets.forced = marked(Disposition::FORCED);
    packets.hearing_impaired = marked(Disposition::HEARING_IMPAIRED);
    packets.default = marked(Disposition::DEFAULT);
}

/// What kind of track is read.
enum Kind {
    /// Text: ASS itself, or another format as its decoder gives it in ASS.
    Text { native: bool, styles: ass::Styles },
    /// Blu-ray pictures.
    Pgs { claims: guard::Claims },
    /// DVD pictures.
    Dvd,
    /// Broadcast pictures.
    Dvb { claims: guard::Claims },
}

/// The track being read.
struct Track {
    codec: String,
    setup: Vec<u8>,
    time_base: TimeBase,
    decoder: Decoder,
    kind: Kind,
}

fn opened(
    codec: &str,
    setup: &[u8],
    time_base: TimeBase,
) -> Result<(Decoder, Kind), ProviderError> {
    let pictures = PICTURES.contains(&codec);
    let decoder =
        Decoder::open(codec, setup, (time_base.num, time_base.den), pictures).map_err(|why| {
            cibucan::error::unsupported(&format!("`cues` cannot read {codec}: {why}"))
        })?;
    let kind = match codec {
        "hdmv_pgs_subtitle" => Kind::Pgs {
            claims: guard::Claims::default(),
        },
        "dvd_subtitle" => Kind::Dvd,
        "dvb_subtitle" => Kind::Dvb {
            claims: guard::Claims::default(),
        },
        _ => Kind::Text {
            native: matches!(codec, "ass" | "ssa"),
            styles: ass::Styles::of(&decoder.header()),
        },
    };
    Ok((decoder, kind))
}

/// The part: packets of one subtitle track in, screens out.
#[derive(Default)]
pub(super) struct Cues {
    track: Option<Track>,
    screens: screen::Screens,
    out: VecDeque<Unit>,
    telling: Telling,
    input_ended: bool,
    /// The last packet's place.
    last: Option<i64>,
    /// The place of the first packet of an event the decoder is still gathering.
    since: Option<i64>,
    /// Something was passed over since the last screen.
    gap: bool,
    skipped: u64,
    why: String,
}

impl Cues {
    pub(super) fn new() -> Cues {
        Cues::default()
    }

    fn skip(&mut self, why: &str) {
        self.gap = true;
        self.since = None;
        self.skipped += 1;
        // The first of them is said; a damaged track has as many as it has packets.
        if self.skipped == 1 {
            told(&format!("cues: a packet was passed over: {why}"));
        }
        self.why = why.to_string();
    }

    /// The decoder anew: what it gathered is of another place.
    fn begin_anew(&mut self) {
        self.since = None;
        let Some(track) = &mut self.track else {
            return;
        };
        if let Ok((decoder, kind)) = opened(&track.codec, &track.setup, track.time_base) {
            track.decoder = decoder;
            track.kind = kind;
        }
    }

    fn give(&mut self, placed: Vec<screen::Placed>) {
        for placed in placed {
            let mut unit = unit_of_vec(placed.screen.to_bytes());
            unit.set_place(placed.at, placed.length);
            unit.set_order(placed.at);
            let gap = if core::mem::take(&mut self.gap) {
                flags::GAP
            } else {
                0
            };
            unit.set_flags(unit.flags() | flags::BEGINS | gap);
            self.out.push_back(unit);
            self.telling.made();
        }
    }

    fn read(&mut self, unit: &Unit) {
        let data = unit.bytes(0).unwrap_or(&[]);
        let pts = unit.start();
        if unit.flags() & flags::GAP != 0 {
            self.gap = true;
            self.begin_anew();
        }
        if self.last.is_some_and(|last| pts < last) {
            self.screens.drop_all();
            self.begin_anew();
        }
        self.last = Some(pts);
        if data.is_empty() {
            return;
        }
        if data.len() > PACKET {
            return self.skip("a packet too large");
        }
        // A disc's event says its length first, so a packet as long as it says is not the rest of one cut short,
        // which its decoder would take it for.
        let whole = matches!(data, [high, low, ..] if usize::from(u16::from_be_bytes([*high, *low])) == data.len());
        if whole
            && self.since.is_some()
            && matches!(&self.track, Some(track) if matches!(track.kind, Kind::Dvd))
        {
            self.gap = true;
            self.begin_anew();
        }
        let Some(track) = &mut self.track else {
            return;
        };
        let claimed = match &mut track.kind {
            Kind::Pgs { claims } => claims.take(data),
            Kind::Dvb { claims } => claims.take_regions(data),
            _ => Ok(()),
        };
        if let Err(why) = claimed {
            return self.skip(why);
        }
        let length = i64::try_from(unit.length()).unwrap_or(0);
        let read = match track.decoder.decode(data, pts, length) {
            // Only a disc's decoder keeps a packet for the next: another that read nothing said nothing.
            Ok(libraries::Read::Waiting) if !matches!(track.kind, Kind::Dvd) => {
                Ok(libraries::Read::Nothing)
            }
            read => read,
        };
        let mut made = Vec::new();
        match read {
            Err(why) => return self.skip(&why),
            Ok(libraries::Read::Waiting) => {
                self.since.get_or_insert(pts);
            }
            Ok(libraries::Read::Nothing) => {
                self.since = None;
                match track.kind {
                    // Text with nothing in it still says that time passed.
                    Kind::Text { .. } => self.screens.text(pts, None, Vec::new(), &mut made),
                    // A disc's picture of nothing takes the one before it off.
                    Kind::Dvd => {
                        let canvas = canvas_of(&track.decoder);
                        self.screens
                            .pictures(pts, None, canvas, None, Vec::new(), &mut made);
                    }
                    Kind::Pgs { .. } | Kind::Dvb { .. } => {}
                }
            }
            Ok(libraries::Read::Shows(decoded)) => {
                let base = self.since.take().unwrap_or(pts);
                if let Err(why) = show(track, &mut self.screens, base, decoded, &mut made) {
                    // A broadcast's decoder keeps the first canvas a page said, a damaged one too.
                    if matches!(track.kind, Kind::Dvb { .. }) {
                        self.begin_anew();
                    }
                    return self.skip(why);
                }
            }
        }
        self.give(made);
    }
}

/// The canvas a decoder of pictures knows of, else the one of a track that says none.
fn canvas_of(decoder: &Decoder) -> CueCanvas {
    let (width, height) = match decoder.canvas() {
        (0, _) | (_, 0) => CANVAS,
        said => said,
    };
    CueCanvas { width, height }
}

/// What one event shows, placed at `base`.
fn show(
    track: &Track,
    screens: &mut screen::Screens,
    base: i64,
    decoded: Decoded,
    made: &mut Vec<screen::Placed>,
) -> Result<(), &'static str> {
    let places = |ms: u32| track.time_base.place(i64::from(ms)).unwrap_or(0);
    let at = base.saturating_add(places(decoded.begins_ms));
    // A broadcast's page says how long to wait for the next, not when it ends.
    let end = decoded.ends_ms.map(places);
    match &track.kind {
        Kind::Text { native, styles } => {
            let mut lines = Vec::new();
            for rect in &decoded.rects {
                if let Rect::Event(event) = rect {
                    lines.extend(ass::lines(event, styles, *native));
                    lines.truncate(ass::LINES);
                }
            }
            let until = end.map(|end| base.saturating_add(end));
            screens.text(at, until, lines, made);
        }
        kind => {
            let canvas = canvas_of(&track.decoder);
            let pictures = pictures(&decoded.rects, canvas)?;
            let (until, time_out) = match kind {
                Kind::Dvb { .. } => (None, end.and_then(|end| u64::try_from(end).ok())),
                _ => (end.map(|end| base.saturating_add(end)), None),
            };
            screens.pictures(at, until, canvas, time_out, pictures, made);
        }
    }
    Ok(())
}

/// The pictures of an event, each within the canvas, written as PNG.
fn pictures(rects: &[Rect], canvas: CueCanvas) -> Result<Vec<CuePicture>, &'static str> {
    if !(1..=SIDE).contains(&canvas.width) || !(1..=SIDE).contains(&canvas.height) {
        return Err("a canvas out of bounds");
    }
    let bitmaps: Vec<&Bitmap> = rects
        .iter()
        .filter_map(|rect| match rect {
            Rect::Picture(bitmap) => Some(bitmap),
            Rect::Event(_) => None,
        })
        .collect();
    if bitmaps.len() > PICTURES_AT_ONCE {
        return Err("too many pictures at once");
    }
    let mut made = Vec::with_capacity(bitmaps.len());
    for bitmap in bitmaps {
        let (Ok(x), Ok(y)) = (u32::try_from(bitmap.x), u32::try_from(bitmap.y)) else {
            return Err("a picture left of or above the canvas");
        };
        let within =
            |from: u32, size: u32, most: u32| from.checked_add(size).is_some_and(|end| end <= most);
        if !within(x, bitmap.width, canvas.width) || !within(y, bitmap.height, canvas.height) {
            return Err("a picture past the canvas");
        }
        let png = libraries::png(bitmap).map_err(|_| "a picture was not written")?;
        made.push(CuePicture {
            x,
            y,
            width: bitmap.width,
            height: bitmap.height,
            forced: bitmap.forced,
            png: Bytes::from(png),
        });
    }
    Ok(made)
}

impl Part for Cues {
    fn described(&mut self, _input: u32, description: &Map) -> Result<(), ProviderError> {
        let packets = PacketDescription::of(description)
            .ok_or_else(|| cibucan::error::bad_value("`cues` takes packets of a subtitle track"))?;
        let codec = packets.codec.as_str();
        if packets.medium != "text" || !(TEXT.contains(&codec) || PICTURES.contains(&codec)) {
            return Err(cibucan::error::unsupported(&format!(
                "`cues` reads a subtitle track, not {} of {codec} (`split` gives one alone with the option \
                 `text_track`)",
                packets.medium
            )));
        }
        let time_base = packets.time_base;
        if time_base.num == 0 || time_base.den == 0 {
            return Err(cibucan::error::bad_value("a track with no time base"));
        }
        let setup = packets.setup.as_ref().map_or(&[][..], AsRef::as_ref);
        if setup.len() > SETUP {
            return Err(cibucan::error::bad_value("a track's setup too large"));
        }
        let same = self.track.as_ref().is_some_and(|track| {
            track.codec == codec && track.setup == setup && track.time_base == time_base
        });
        if !same {
            let (decoder, kind) = opened(codec, setup, time_base)?;
            self.screens.drop_all();
            (self.last, self.since) = (None, None);
            self.track = Some(Track {
                codec: codec.to_string(),
                setup: setup.to_vec(),
                time_base,
                decoder,
                kind,
            });
        }
        let holds = if PICTURES.contains(&codec) {
            content::PICTURES
        } else {
            content::TEXT
        };
        let said = CueDescription {
            time_base,
            codec: codec.to_string(),
            content: holds.to_string(),
            track: packets.track,
            language: packets.language,
            title: packets.title,
            forced: packets.forced,
            hearing_impaired: packets.hearing_impaired,
            default: packets.default,
        };
        self.telling.say(said.to_map(), false);
        Ok(())
    }

    fn put(&mut self, _input: u32, unit: Unit) -> Result<Option<Unit>, ProviderError> {
        if self.track.is_none() {
            return Err(cibucan::error::bad_value(
                "packets before their description",
            ));
        }
        if self.out.len() >= ROOM {
            return Ok(Some(unit));
        }
        self.read(&unit);
        Ok(None)
    }

    fn end(&mut self, _input: u32) -> Result<(), ProviderError> {
        if !self.input_ended {
            self.input_ended = true;
            let mut made = Vec::new();
            self.screens.end(&mut made);
            self.give(made);
        }
        Ok(())
    }

    fn take(&mut self, _output: u32) -> Result<Option<Unit>, ProviderError> {
        let unit = self.out.pop_front();
        if unit.is_some() {
            self.telling.taken();
        }
        Ok(unit)
    }

    fn ended(&self, _output: u32) -> bool {
        self.input_ended && self.out.is_empty()
    }

    fn describe(&self, _output: u32) -> Option<Map> {
        self.telling.describe()
    }

    fn changes(&self, _output: u32) -> u64 {
        self.telling.changes()
    }

    fn state(&self) -> String {
        format!(
            "cues: {} waiting, {} packets passed over {}",
            self.out.len(),
            self.skipped,
            self.why
        )
    }
}
