//! What a coded stream says of its own pictures, read from its headers, and packets reframed as the decoders take
//! them.
//!
//! Media Foundation answers a range and a pixel shape for a stream that states neither, so what it says of colour
//! is never repeated: the sequence header is read here, and what it does not state stays unstated.

use alloc::vec::Vec;

use cibucan_media::forms::colour::{matrix, primaries, range, transfer};

/// The codecs this engine decodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Codec {
    H264,
    Hevc,
    Av1,
}

impl Codec {
    pub(crate) const ALL: [Codec; 3] = [Codec::H264, Codec::Hevc, Codec::Av1];

    pub(crate) fn of(name: &str) -> Option<Codec> {
        Codec::ALL.into_iter().find(|codec| codec.name() == name)
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
            Codec::Av1 => "av1",
        }
    }

    /// As a person says it.
    pub(crate) fn spoken(self) -> &'static str {
        match self {
            Codec::H264 => "H.264",
            Codec::Hevc => "HEVC",
            Codec::Av1 => "AV1",
        }
    }
}

/// What a sequence header states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Facts {
    /// Bits of a sample of light.
    pub bits: u32,
    /// Light and colour difference, the colour at half the width and height.
    pub half_colour: bool,
    pub interlaced: Option<bool>,
    pub matrix: Option<&'static str>,
    pub range: Option<&'static str>,
    pub primaries: Option<&'static str>,
    pub transfer: Option<&'static str>,
    pub pixel_aspect: Option<(u32, u32)>,
}

impl Facts {
    /// What both state alike: of a packet that carries several sequence headers, which one its pictures use is not
    /// known here, so where they differ nothing is said.
    fn agreed(self, other: Facts) -> Facts {
        fn same<T: PartialEq>(a: Option<T>, b: Option<T>) -> Option<T> {
            if a == b { a } else { None }
        }
        Facts {
            bits: other.bits,
            half_colour: self.half_colour && other.half_colour,
            interlaced: same(self.interlaced, other.interlaced),
            matrix: same(self.matrix, other.matrix),
            range: same(self.range, other.range),
            primaries: same(self.primaries, other.primaries),
            transfer: same(self.transfer, other.transfer),
            pixel_aspect: same(self.pixel_aspect, other.pixel_aspect),
        }
    }

    fn colours(&mut self, first: u32, second: u32, third: u32) {
        // The code points of ITU-T H.273, which all three codecs use; 2 is "unspecified".
        self.primaries = match first {
            1 => Some(primaries::BT709),
            5 => Some(primaries::BT601_625),
            6 | 7 => Some(primaries::BT601_525),
            9 => Some(primaries::BT2020),
            12 => Some(primaries::DISPLAY_P3),
            _ => None,
        };
        self.transfer = match second {
            1 | 6 | 14 | 15 => Some(transfer::BT709),
            8 => Some(transfer::LINEAR),
            13 => Some(transfer::SRGB),
            16 => Some(transfer::PQ),
            18 => Some(transfer::HLG),
            _ => None,
        };
        self.matrix = match third {
            0 => Some(matrix::RGB),
            1 => Some(matrix::BT709),
            5 => Some(matrix::BT601_625),
            6 => Some(matrix::BT601_525),
            9 => Some(matrix::BT2020),
            10 => Some(matrix::BT2020_CONSTANT),
            _ => None,
        };
    }
}

fn range_of(full: u32) -> &'static str {
    if full == 1 {
        range::FULL
    } else {
        range::LIMITED
    }
}

/// What the sequence headers of `stream` state; `None` when it carries none that can be read. H.264 and HEVC with
/// start codes, AV1 as its low-overhead units.
pub(crate) fn facts(codec: Codec, stream: &[u8]) -> Option<Facts> {
    let mut all: Option<Facts> = None;
    let mut add = |found: Option<Facts>| {
        if let Some(found) = found {
            all = Some(all.map_or(found, |have| have.agreed(found)));
        }
    };
    match codec {
        Codec::H264 => {
            for unit in units(stream) {
                if unit.first().is_some_and(|head| head & 0x1F == 7) {
                    add(h264(&plain(&unit[1..])));
                }
            }
        }
        Codec::Hevc => {
            for unit in units(stream) {
                if unit.len() > 2 && (unit[0] >> 1) & 0x3F == 33 {
                    add(hevc(&plain(&unit[2..])));
                }
            }
        }
        Codec::Av1 => {
            for (kind, body) in open_units(stream) {
                if kind == 1 {
                    add(av1(body));
                }
            }
        }
    }
    all
}

/// The headers `stream` carries for the pictures after it, as they go before another packet: parameter sets with
/// start codes, or AV1's sequence header.
pub(crate) fn headers(codec: Codec, stream: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if codec == Codec::Av1 {
        if let Some((_, body)) = open_units(stream).find(|(kind, _)| *kind == 1) {
            // A sequence header is far below the 128 bytes one byte of length counts to.
            if let Ok(len @ 0..128) = u8::try_from(body.len()) {
                out.extend_from_slice(&[1 << 3 | 2, len]);
                out.extend_from_slice(body);
            }
        }
        return out;
    }
    for unit in units(stream) {
        let is_header = unit.first().is_some_and(|head| match codec {
            Codec::H264 => matches!(head & 0x1F, 7 | 8),
            _ => matches!((head >> 1) & 0x3F, 32..=34),
        });
        if is_header {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(unit);
        }
    }
    out
}

/// The sequence headers of `stream` as they are, for telling whether another sequence begins: only then may the size
/// or the depth change, and only with a picture that stands alone.
pub(crate) fn sequences(codec: Codec, stream: &[u8]) -> Vec<u8> {
    let is_one = |unit: &&[u8]| match codec {
        Codec::H264 => unit.first().is_some_and(|head| head & 0x1F == 7),
        _ => unit.first().is_some_and(|head| (head >> 1) & 0x3F == 33),
    };
    if codec == Codec::Av1 {
        let bodies = open_units(stream).filter(|(kind, _)| *kind == 1);
        return bodies.flat_map(|(_, body)| body.iter().copied()).collect();
    }
    units(stream).filter(is_one).flatten().copied().collect()
}

/// Whether nothing from this packet on looks back past it.
pub(crate) fn cuts(codec: Codec, stream: &[u8]) -> bool {
    if codec == Codec::Av1 {
        // A frame, or its header: not one shown before, a key frame, shown at once.
        return open_units(stream).any(|(kind, body)| {
            matches!(kind, 3 | 6) && body.first().is_some_and(|head| head >> 4 == 1)
        });
    }
    units(stream).any(|unit| match (codec, unit.first()) {
        (Codec::H264, Some(head)) => head & 0x1F == 5,
        (Codec::Hevc, Some(head)) => matches!((head >> 1) & 0x3F, 19 | 20),
        _ => false,
    })
}

/// The units of a stream with start codes, each without its code.
fn units(stream: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut at = next_code(stream, 0).map(|found| found + 3);
    core::iter::from_fn(move || {
        let begin = at?;
        let next = next_code(stream, begin);
        at = next.map(|found| found + 3);
        let end = next.unwrap_or(stream.len());
        Some(&stream[begin..end])
    })
}

/// Where the next `00 00 01` at or after `from` is.
fn next_code(stream: &[u8], from: usize) -> Option<usize> {
    let mut at = from;
    while at + 3 <= stream.len() {
        match stream[at + 2] {
            0 => at += 1,
            1 if stream[at] == 0 && stream[at + 1] == 0 => return Some(at),
            _ => at += 3,
        }
    }
    None
}

/// A unit's bytes without the `03` that keeps start codes out of it. Headers are short: what is past them is not
/// needed, so no more than a kilobyte is read.
fn plain(unit: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(unit.len().min(1024));
    let mut zeros = 0;
    for byte in unit.iter().take(1024) {
        if zeros >= 2 && *byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if *byte == 0 { zeros + 1 } else { 0 };
        out.push(*byte);
    }
    out
}

/// Whether `packet` can be handed to a decoder. AV1's units fill it to its end: one cut short does not, and a driver
/// handed it may give nothing from there on. One of H.264 or HEVC begins with a start code: one without is taken for
/// a part of the next, whose picture then has the time of this one.
pub(crate) fn is_whole(codec: Codec, packet: &[u8]) -> bool {
    if codec != Codec::Av1 {
        return next_code(packet, 0).is_some_and(|at| packet[..at].iter().all(|byte| *byte == 0));
    }
    let mut rest = packet;
    while let Some((_, _, after)) = open_unit(rest) {
        rest = after;
    }
    rest.is_empty()
}

/// AV1's units: each one's kind and body. Stops at the first that does not fit.
fn open_units(stream: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    let mut rest = stream;
    core::iter::from_fn(move || {
        let (kind, body, after) = open_unit(rest)?;
        rest = after;
        Some((kind, body))
    })
}

/// The first of AV1's units in `stream`: its kind, its body and what is after it.
fn open_unit(stream: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let head = *stream.first()?;
    let mut at = if head & 4 != 0 { 2 } else { 1 };
    let len = if head & 2 != 0 {
        let mut len = 0u64;
        for shift in 0..8 {
            let byte = *stream.get(at)?;
            at += 1;
            len |= u64::from(byte & 0x7F) << (shift * 7);
            if byte & 0x80 == 0 {
                break;
            }
        }
        usize::try_from(len).ok()?
    } else {
        stream.len().checked_sub(at)?
    };
    let end = at.checked_add(len)?;
    Some(((head >> 3) & 0xF, stream.get(at..end)?, &stream[end..]))
}

/// A reader of bits, most significant first; every read past the end is `None`.
struct Bits<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.bytes.get(self.at / 8)?;
        let bit = (byte >> (7 - self.at % 8)) & 1;
        self.at += 1;
        Some(u32::from(bit))
    }

    fn flag(&mut self) -> Option<bool> {
        self.bit().map(|bit| bit == 1)
    }

    fn take(&mut self, count: u32) -> Option<u32> {
        let mut value = 0;
        for _ in 0..count {
            value = (value << 1) | self.bit()?;
        }
        Some(value)
    }

    fn skip(&mut self, count: u32) -> Option<()> {
        self.at = self.at.checked_add(count as usize)?;
        (self.at <= self.bytes.len() * 8).then_some(())
    }

    /// An Exp-Golomb number, as H.264 and HEVC write them.
    fn golomb(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some(((1u64 << zeros) - 1 + u64::from(self.take(zeros)?)) as u32)
    }

    /// One the specification bounds by `most`: past it, what is read is no header.
    fn golomb_to(&mut self, most: u32) -> Option<u32> {
        self.golomb().filter(|value| *value <= most)
    }
}

/// A sequence parameter set of ITU-T H.264 (7.3.2.1.1), after the unit's first byte.
fn h264(bytes: &[u8]) -> Option<Facts> {
    let mut bits = Bits { bytes, at: 0 };
    let profile = bits.take(8)?;
    bits.skip(16)?;
    bits.golomb()?;
    let mut facts = Facts {
        bits: 8,
        half_colour: true,
        ..Facts::default()
    };
    if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&profile) {
        let colour = bits.golomb()?;
        if colour == 3 {
            bits.bit()?;
        }
        facts.half_colour = colour == 1;
        facts.bits = 8 + bits.golomb_to(8)?;
        bits.golomb()?;
        bits.bit()?;
        if bits.flag()? {
            for list in 0..if colour == 3 { 12 } else { 8 } {
                if bits.flag()? {
                    let (mut last, mut next) = (8i64, 8i64);
                    for _ in 0..if list < 6 { 16 } else { 64 } {
                        if next != 0 {
                            next = (last + signed(bits.golomb()?) + 256) % 256;
                        }
                        last = if next == 0 { last } else { next };
                    }
                }
            }
        }
    }
    bits.golomb()?;
    match bits.golomb()? {
        0 => {
            bits.golomb()?;
        }
        1 => {
            bits.bit()?;
            bits.golomb()?;
            bits.golomb()?;
            for _ in 0..bits.golomb()?.min(256) {
                bits.golomb()?;
            }
        }
        _ => {}
    }
    bits.golomb()?;
    bits.bit()?;
    bits.golomb()?;
    bits.golomb()?;
    let whole_pictures_only = bits.flag()?;
    // Field coding allowed says only that some picture may be interlaced; that none is, is stated by its absence.
    facts.interlaced = whole_pictures_only.then_some(false);
    if !whole_pictures_only {
        bits.bit()?;
    }
    bits.bit()?;
    if bits.flag()? {
        for _ in 0..4 {
            bits.golomb()?;
        }
    }
    if bits.flag()? {
        usability(&mut bits, &mut facts);
    }
    Some(facts)
}

fn signed(code: u32) -> i64 {
    let half = i64::from(code.div_ceil(2));
    if code % 2 == 1 { half } else { -half }
}

/// The start of the video usability information, alike in H.264 (E.1.1) and HEVC (E.2.1). What is cut short states
/// what came before the cut.
fn usability(bits: &mut Bits<'_>, facts: &mut Facts) -> Option<()> {
    /// Table E-1: the shapes with a number of their own, from 1.
    const SHAPES: [(u32, u32); 16] = [
        (1, 1),
        (12, 11),
        (10, 11),
        (16, 11),
        (40, 33),
        (24, 11),
        (20, 11),
        (32, 11),
        (80, 33),
        (18, 11),
        (15, 11),
        (64, 33),
        (160, 99),
        (4, 3),
        (3, 2),
        (2, 1),
    ];
    if bits.flag()? {
        let shape = match bits.take(8)? {
            255 => Some((bits.take(16)?, bits.take(16)?)),
            0 => None,
            known => SHAPES.get(known as usize - 1).copied(),
        };
        facts.pixel_aspect = shape.filter(|(width, height)| *width > 0 && *height > 0);
    }
    if bits.flag()? {
        bits.bit()?;
    }
    if bits.flag()? {
        bits.skip(3)?;
        facts.range = Some(range_of(bits.bit()?));
        if bits.flag()? {
            let (first, second, third) = (bits.take(8)?, bits.take(8)?, bits.take(8)?);
            facts.colours(first, second, third);
        }
    }
    Some(())
}

/// A sequence parameter set of ITU-T H.265 (7.3.2.2), after the unit's two bytes.
fn hevc(bytes: &[u8]) -> Option<Facts> {
    let mut bits = Bits { bytes, at: 0 };
    bits.skip(4)?;
    let layers = bits.take(3)?;
    bits.bit()?;
    // The general profile, its flags and its level, then those of each layer that has its own.
    bits.skip(40)?;
    let progressive = bits.flag()?;
    let interlaced = bits.flag()?;
    bits.skip(46)?;
    bits.skip(8)?;
    let mut own = [(false, false); 8];
    for own in own.iter_mut().take(layers as usize) {
        *own = (bits.flag()?, bits.flag()?);
    }
    if layers > 0 {
        bits.skip(2 * (8 - layers))?;
    }
    for (profile, level) in own.iter().take(layers as usize) {
        bits.skip(if *profile { 88 } else { 0 } + if *level { 8 } else { 0 })?;
    }
    bits.golomb()?;
    let colour = bits.golomb()?;
    if colour == 3 {
        bits.bit()?;
    }
    bits.golomb()?;
    bits.golomb()?;
    if bits.flag()? {
        for _ in 0..4 {
            bits.golomb()?;
        }
    }
    let mut facts = Facts {
        bits: 8 + bits.golomb_to(8)?,
        half_colour: colour == 1,
        interlaced: match (progressive, interlaced) {
            (true, false) => Some(false),
            (false, true) => Some(true),
            _ => None,
        },
        ..Facts::default()
    };
    // What follows only stands between here and what the pictures look like: cut short, that is not stated.
    let _ = hevc_rest(&mut bits, layers, &mut facts);
    Some(facts)
}

fn hevc_rest(bits: &mut Bits<'_>, layers: u32, facts: &mut Facts) -> Option<()> {
    bits.golomb()?;
    let order_bits = bits.golomb_to(12)? + 4;
    let rounds = if bits.flag()? { layers + 1 } else { 1 };
    for _ in 0..rounds * 3 + 6 {
        bits.golomb()?;
    }
    if bits.flag()? && bits.flag()? {
        for size in 0..4 {
            for _ in 0..if size == 3 { 2 } else { 6 } {
                if !bits.flag()? {
                    bits.golomb()?;
                    continue;
                }
                if size > 1 {
                    bits.golomb()?;
                }
                for _ in 0..(1 << (4 + (size << 1))).min(64) {
                    bits.golomb()?;
                }
            }
        }
    }
    bits.skip(2)?;
    if bits.flag()? {
        bits.skip(8)?;
        bits.golomb()?;
        bits.golomb()?;
        bits.bit()?;
    }
    let sets = bits.golomb()?;
    let mut before = 0u32;
    for set in 0..sets.min(64) {
        before = references(bits, set, before)?;
    }
    if bits.flag()? {
        for _ in 0..bits.golomb()?.min(32) {
            bits.skip(order_bits + 1)?;
        }
    }
    bits.skip(2)?;
    if bits.flag()? {
        usability(bits, facts)?;
    }
    Some(())
}

/// One short-term reference picture set (7.3.7): how many pictures it names, given how many the one before it did.
fn references(bits: &mut Bits<'_>, set: u32, before: u32) -> Option<u32> {
    if set > 0 && bits.flag()? {
        bits.bit()?;
        bits.golomb()?;
        let mut count = 0;
        for _ in 0..=before {
            let used = bits.flag()?;
            if used || bits.flag()? {
                count += 1;
            }
        }
        return Some(count);
    }
    let count = bits.golomb()?.checked_add(bits.golomb()?)?;
    if count > 32 {
        return None;
    }
    for _ in 0..count {
        bits.golomb()?;
        bits.bit()?;
    }
    Some(count)
}

/// AV1's sequence header (5.5 of its specification).
fn av1(bytes: &[u8]) -> Option<Facts> {
    let mut bits = Bits { bytes, at: 0 };
    let profile = bits.take(3)?;
    bits.bit()?;
    let reduced = bits.flag()?;
    if reduced {
        bits.skip(5)?;
    } else {
        let mut delay_bits = None;
        if bits.flag()? {
            bits.skip(64)?;
            if bits.flag()? {
                let mut zeros = 0u32;
                while !bits.flag()? {
                    zeros = zeros.saturating_add(1);
                }
                bits.skip(if zeros < 32 { zeros } else { 0 })?;
            }
            if bits.flag()? {
                delay_bits = Some(bits.take(5)? + 1);
                bits.skip(42)?;
            }
        }
        let shown = bits.flag()?;
        for _ in 0..=bits.take(5)? {
            bits.skip(12)?;
            if bits.take(5)? > 7 {
                bits.bit()?;
            }
            if let Some(delay) = delay_bits
                && bits.flag()?
            {
                bits.skip(delay * 2 + 1)?;
            }
            if shown && bits.flag()? {
                bits.skip(4)?;
            }
        }
    }
    let (width, height) = (bits.take(4)? + 1, bits.take(4)? + 1);
    bits.skip(width + height)?;
    if !reduced && bits.flag()? {
        bits.skip(7)?;
    }
    bits.skip(3)?;
    if !reduced {
        bits.skip(4)?;
        let ordered = bits.flag()?;
        if ordered {
            bits.skip(2)?;
        }
        let screen = bits.flag()? || bits.flag()?;
        if screen && !bits.flag()? {
            bits.bit()?;
        }
        if ordered {
            bits.skip(3)?;
        }
    }
    bits.skip(3)?;
    let high = bits.flag()?;
    let twelve = profile == 2 && high && bits.flag()?;
    let grey = profile != 1 && bits.flag()?;
    let mut facts = Facts {
        bits: match (high, twelve) {
            (_, true) => 12,
            (true, _) => 10,
            _ => 8,
        },
        half_colour: profile == 0 && !grey,
        interlaced: Some(false),
        ..Facts::default()
    };
    if bits.flag()? {
        let (first, second, third) = (bits.take(8)?, bits.take(8)?, bits.take(8)?);
        facts.colours(first, second, third);
        if (first, second, third) == (1, 13, 0) {
            facts.range = Some(range::FULL);
            return Some(facts);
        }
    }
    facts.range = Some(range_of(bits.bit()?));
    Some(facts)
}

/// The bytes of the unit that marks where a picture begins, when `packet` begins with one: AV1's temporal delimiter,
/// or the delimiter of H.264 and HEVC.
pub(crate) fn mark(codec: Codec, packet: &[u8]) -> usize {
    let delimiter = |unit: &[u8]| match codec {
        Codec::H264 => unit.first().is_some_and(|head| head & 0x1F == 9),
        Codec::Hevc => unit.first().is_some_and(|head| (head >> 1) & 0x3F == 35),
        Codec::Av1 => false,
    };
    if codec == Codec::Av1 {
        return if packet.starts_with(&[0x12, 0]) { 2 } else { 0 };
    }
    let Some(first) = next_code(packet, 0).filter(|at| *at < 2) else {
        return 0;
    };
    if !delimiter(&packet[first + 3..]) {
        return 0;
    }
    match next_code(packet, first + 3) {
        // The next code may be of four bytes.
        Some(next) if packet[next - 1] == 0 => next - 1,
        Some(next) => next,
        None => packet.len(),
    }
}

/// Writes `packet`, units each after its length in `size` bytes, into `out` with start codes; `false` when the
/// lengths do not add up, and what fitted before that is still written.
pub(crate) fn with_start_codes(packet: &[u8], size: u32, out: &mut Vec<u8>) -> bool {
    let size = size as usize;
    let mut rest = packet;
    while !rest.is_empty() {
        let Some((head, body)) = rest.split_at_checked(size) else {
            return false;
        };
        let len = head
            .iter()
            .fold(0usize, |len, byte| (len << 8) | usize::from(*byte));
        let Some((unit, after)) = body.split_at_checked(len) else {
            return false;
        };
        if !unit.is_empty() {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(unit);
        }
        rest = after;
    }
    true
}

/// What a decoder is given before the first packet, from a container's `setup`: the parameter sets of `avcC` and
/// `hvcC` with start codes, the units of `av1C`, or the setup itself when it is in the stream's own form. `None`
/// when it is none of these.
pub(crate) fn opening(codec: Codec, setup: &[u8]) -> Option<Vec<u8>> {
    if codec != Codec::Av1 && (setup.starts_with(&[0, 0, 1]) || setup.starts_with(&[0, 0, 0, 1])) {
        return Some(setup.to_vec());
    }
    let mut out = Vec::new();
    match codec {
        Codec::H264 => {
            let mut rest = setup.get(5..).filter(|_| setup[0] == 1)?;
            // The count of sequence sets is in five bits, that of picture sets in eight.
            for mask in [0x1F, 0xFF] {
                let (count, after) = rest.split_first()?;
                rest = after;
                for _ in 0..count & mask {
                    rest = one_set(rest, &mut out)?;
                }
            }
        }
        Codec::Hevc => {
            let mut rest = setup.get(22..).filter(|_| setup[0] == 1)?;
            let (arrays, after) = rest.split_first()?;
            rest = after;
            for _ in 0..*arrays {
                let count = rest.get(1..3)?;
                let count = u16::from_be_bytes([count[0], count[1]]);
                rest = &rest[3..];
                for _ in 0..count {
                    rest = one_set(rest, &mut out)?;
                }
            }
        }
        // Marker and version, then the profile and what else a player checks, then the units.
        Codec::Av1 if setup.first() == Some(&0x81) => out.extend_from_slice(setup.get(4..)?),
        Codec::Av1 => out.extend_from_slice(setup),
    }
    Some(out)
}

fn one_set<'a>(from: &'a [u8], out: &mut Vec<u8>) -> Option<&'a [u8]> {
    let (len, rest) = from.split_at_checked(2)?;
    let (set, rest) = rest.split_at_checked(usize::from(u16::from_be_bytes([len[0], len[1]])))?;
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(set);
    Some(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes bits as the readers above read them.
    #[derive(Default)]
    struct Writer {
        bits: Vec<bool>,
    }

    impl Writer {
        fn put(&mut self, value: u32, count: u32) -> &mut Writer {
            for at in (0..count).rev() {
                self.bits.push((value >> at) & 1 == 1);
            }
            self
        }

        fn golomb(&mut self, value: u32) -> &mut Writer {
            let len = (value + 1).ilog2();
            self.put(0, len).put(value + 1, len + 1)
        }

        /// The bytes, with a `03` wherever a start code would be.
        fn unit(&self) -> Vec<u8> {
            let mut out = Vec::new();
            let mut zeros = 0;
            for byte in self.bytes() {
                if zeros >= 2 && byte <= 3 {
                    out.push(3);
                    zeros = 0;
                }
                zeros = if byte == 0 { zeros + 1 } else { 0 };
                out.push(byte);
            }
            out
        }

        fn bytes(&self) -> Vec<u8> {
            self.bits
                .chunks(8)
                .map(|bits| {
                    (0..8).fold(0, |byte, at| {
                        (byte << 1) | u8::from(bits.get(at).copied().unwrap_or(at == bits.len()))
                    })
                })
                .collect()
        }
    }

    /// What a stream may state of its colour: full range or not, and the three code points.
    type Colour = Option<(bool, Option<(u32, u32, u32)>)>;

    fn usability_of(writer: &mut Writer, shape: Option<(u32, u32)>, colour: Colour) {
        match shape {
            Some((width, height)) => writer.put(1, 1).put(255, 8).put(width, 16).put(height, 16),
            None => writer.put(0, 1),
        };
        writer.put(0, 1);
        match colour {
            Some((full, points)) => {
                writer.put(1, 1).put(5, 3).put(u32::from(full), 1);
                match points {
                    Some((a, b, c)) => writer.put(1, 1).put(a, 8).put(b, 8).put(c, 8),
                    None => writer.put(0, 1),
                };
            }
            None => {
                writer.put(0, 1);
            }
        }
        writer.put(0, 12);
    }

    fn h264_stream(high: bool, shape: Option<(u32, u32)>, colour: Colour) -> Vec<u8> {
        let mut writer = Writer::default();
        writer
            .put(if high { 110 } else { 77 }, 8)
            .put(0, 8)
            .put(40, 8)
            .golomb(0);
        if high {
            writer.golomb(1).golomb(2).golomb(2).put(0, 1).put(0, 1);
        }
        writer
            .golomb(0)
            .golomb(0)
            .golomb(2)
            .golomb(2)
            .put(0, 1)
            .golomb(119)
            .golomb(67)
            .put(1, 1)
            .put(1, 1)
            .put(1, 1)
            .golomb(0)
            .golomb(0)
            .golomb(0)
            .golomb(4)
            .put(1, 1);
        usability_of(&mut writer, shape, colour);
        let mut stream = alloc::vec![0, 0, 0, 1, 9, 16, 0, 0, 1, 0x67];
        stream.extend(writer.unit());
        stream.extend([0, 0, 1, 0x68, 1, 2, 3]);
        stream
    }

    #[test]
    fn h264_says_what_its_header_states_and_nothing_else() {
        let quiet = facts(Codec::H264, &h264_stream(false, None, None)).expect("read");
        assert_eq!(
            quiet,
            Facts {
                bits: 8,
                half_colour: true,
                interlaced: Some(false),
                ..Facts::default()
            }
        );
        let full = facts(
            Codec::H264,
            &h264_stream(true, Some((4, 3)), Some((true, Some((9, 16, 9))))),
        )
        .expect("read");
        assert_eq!(full.bits, 10);
        assert_eq!(full.pixel_aspect, Some((4, 3)));
        assert_eq!(full.range, Some(range::FULL));
        assert_eq!(full.matrix, Some(matrix::BT2020));
        assert_eq!(full.primaries, Some(primaries::BT2020));
        assert_eq!(full.transfer, Some(transfer::PQ));
        // The range alone, and code points that say "unspecified".
        let range_only = facts(
            Codec::H264,
            &h264_stream(false, None, Some((false, Some((2, 2, 2))))),
        )
        .expect("read");
        assert_eq!(range_only.range, Some(range::LIMITED));
        assert_eq!(range_only.matrix, None);
        assert_eq!(range_only.primaries, None);
        assert_eq!(range_only.transfer, None);
    }

    #[test]
    fn headers_that_differ_in_one_packet_say_only_what_they_agree_on() {
        let mut stream = h264_stream(false, None, Some((true, Some((1, 1, 1)))));
        stream.extend(h264_stream(false, None, Some((true, Some((9, 1, 9))))));
        let both = facts(Codec::H264, &stream).expect("read");
        assert_eq!(both.range, Some(range::FULL));
        assert_eq!(both.transfer, Some(transfer::BT709));
        assert_eq!(both.matrix, None);
        assert_eq!(both.primaries, None);
    }

    #[test]
    fn hevc_is_read_past_its_reference_sets() {
        let mut writer = Writer::default();
        writer.put(0, 4).put(0, 3).put(1, 1);
        // Main 10, progressive.
        writer
            .put(2, 8)
            .put(0, 32)
            .put(0b1000, 4)
            .put(0, 32)
            .put(0, 12);
        writer
            .put(120, 8)
            .golomb(0)
            .golomb(1)
            .golomb(1920)
            .golomb(1088);
        writer.put(1, 1).golomb(0).golomb(0).golomb(0).golomb(4);
        writer.golomb(2).golomb(2).golomb(4).put(1, 1);
        for _ in 0..9 {
            writer.golomb(1);
        }
        // No scaling lists, no raw blocks, three reference sets of which the second is told from the first.
        writer.put(0, 1).put(0, 2).put(0, 1).golomb(2);
        writer
            .golomb(2)
            .golomb(0)
            .golomb(0)
            .put(1, 1)
            .golomb(0)
            .put(1, 1);
        writer.put(1, 1).put(0, 1).golomb(0).put(0b101, 3).put(1, 1);
        writer.put(0, 1).put(0, 2).put(1, 1);
        usability_of(&mut writer, Some((1, 1)), Some((false, Some((9, 18, 9)))));
        let mut stream = alloc::vec![0, 0, 0, 1, 0x42, 1];
        stream.extend(writer.unit());
        let facts = facts(Codec::Hevc, &stream).expect("read");
        assert_eq!(facts.bits, 10);
        assert!(facts.half_colour);
        assert_eq!(facts.interlaced, Some(false));
        assert_eq!(facts.pixel_aspect, Some((1, 1)));
        assert_eq!(facts.range, Some(range::LIMITED));
        assert_eq!(facts.transfer, Some(transfer::HLG));
        assert_eq!(facts.matrix, Some(matrix::BT2020));
    }

    /// The first bytes of a stream a hardware encoder wrote.
    const AV1: [u8; 24] = [
        0x12, 0x00, 0x0a, 0x14, 0x04, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x7b, 0x00, 0x00,
        0x08, 0xd5, 0x77, 0xf8, 0x6e, 0x21, 0x0c, 0xc0, 0xa0,
    ];

    #[test]
    fn av1_is_read_from_its_sequence_header() {
        let facts = facts(Codec::Av1, &AV1).expect("read");
        assert_eq!(facts.bits, 8);
        assert!(facts.half_colour);
        assert_eq!(facts.matrix, None);
        assert_eq!(facts.range, Some(range::LIMITED));
    }

    #[test]
    fn a_header_cut_anywhere_is_never_a_panic() {
        let full = h264_stream(true, Some((4, 3)), Some((true, Some((9, 16, 9)))));
        for end in 0..full.len() {
            let _ = facts(Codec::H264, &full[..end]);
            let _ = facts(Codec::Hevc, &full[..end]);
            let _ = facts(Codec::Av1, &full[..end]);
            let _ = opening(Codec::H264, &full[end..]);
            let _ = opening(Codec::Hevc, &full[end..]);
        }
        for end in 0..AV1.len() {
            let _ = facts(Codec::Av1, &AV1[..end]);
        }
    }

    #[test]
    fn a_number_past_what_a_header_may_hold_is_refused() {
        // The largest codes there are: added to, they pass the end of 32 bits.
        const HUGE: u32 = u32::MAX - 7;
        let stream = |head: &[u8], writer: &mut Writer| {
            // Ones read on as flags set and codes of zero, to the end of any header.
            for _ in 0..80 {
                writer.put(u32::MAX, 32);
            }
            let mut stream = [&[0, 0, 0, 1], head].concat();
            stream.extend(writer.unit());
            stream
        };
        for depth in [HUGE, 9] {
            let mut writer = Writer::default();
            writer.put(110, 8).put(0, 16).golomb(0).golomb(1);
            writer.golomb(depth);
            let read = facts(Codec::H264, &stream(&[0x67], &mut writer));
            assert_eq!(read, None, "{depth}");
        }
        let hevc = |depth: u32, order: u32| {
            let mut writer = Writer::default();
            writer.put(1, 8).put(0, 32).put(0, 32).put(0, 24).put(0, 8);
            writer.golomb(0).golomb(1).golomb(64).golomb(64).put(0, 1);
            writer.golomb(depth).golomb(0).golomb(order);
            facts(Codec::Hevc, &stream(&[0x42, 1], &mut writer))
        };
        assert_eq!(hevc(HUGE, 0), None);
        assert_eq!(hevc(9, 0), None);
        let sound = hevc(2, 4).expect("read");
        assert_eq!((sound.bits, sound.range), (10, Some(range::FULL)));
        // What came before the number stands, and nothing after it is stated.
        let cut = hevc(2, HUGE + 6).expect("read");
        assert_eq!((cut.bits, cut.range), (10, None));
    }

    #[test]
    fn lengths_become_start_codes() {
        let mut out = Vec::new();
        assert!(with_start_codes(&[0, 2, 7, 8, 0, 1, 9], 2, &mut out));
        assert_eq!(out, [0, 0, 0, 1, 7, 8, 0, 0, 0, 1, 9]);
        out.clear();
        assert!(!with_start_codes(&[0, 1, 7, 0, 9, 9], 2, &mut out));
        assert_eq!(out, [0, 0, 0, 1, 7]);
    }

    #[test]
    fn headers_are_taken_out_to_be_given_again() {
        let avc = [
            0, 0, 1, 9, 16, 0, 0, 1, 0x67, 5, 0, 0, 1, 0x68, 6, 0, 0, 1, 0x65, 7,
        ];
        let own = [0, 0, 0, 1, 0x67, 5, 0, 0, 0, 1, 0x68, 6];
        assert_eq!(headers(Codec::H264, &avc), own);
        assert_eq!(
            facts(Codec::Av1, &headers(Codec::Av1, &AV1)),
            facts(Codec::Av1, &AV1)
        );
        assert!(!headers(Codec::Av1, &AV1).is_empty());
        assert!(headers(Codec::Hevc, &avc[..5]).is_empty());
        assert_eq!(sequences(Codec::H264, &avc), [0x67, 5]);
        assert!(!sequences(Codec::Av1, &AV1).is_empty());
        assert!(cuts(Codec::H264, &avc) && !cuts(Codec::H264, &avc[..15]));
        assert!(cuts(Codec::Av1, &[0x32, 1, 0x10]) && !cuts(Codec::Av1, &[0x32, 1, 0x30]));
        assert!(cuts(Codec::Hevc, &[0, 0, 1, 38, 1]) && !cuts(Codec::Hevc, &[0, 0, 1, 42, 1]));
    }

    #[test]
    fn a_packet_cut_short_is_not_whole() {
        assert!(is_whole(Codec::Av1, &AV1));
        for len in 3..AV1.len() {
            assert!(!is_whole(Codec::Av1, &AV1[..len]), "{len}");
        }
        assert!(is_whole(Codec::H264, &[0, 0, 0, 1, 0x65, 1]));
        assert!(!is_whole(Codec::H264, &[5, 0, 0, 1, 0x65, 1]));
        assert!(!is_whole(Codec::Hevc, &[0, 0, 0]));
    }

    #[test]
    fn the_mark_before_a_picture_is_measured() {
        let avc = [0, 0, 0, 1, 9, 16, 0, 0, 0, 1, 0x65, 1];
        assert_eq!(mark(Codec::H264, &avc), 6);
        assert_eq!(mark(Codec::H264, &avc[6..]), 0);
        assert_eq!(
            mark(Codec::Hevc, &[0, 0, 1, 0x46, 1, 0x50, 0, 0, 1, 0x26]),
            6
        );
        assert_eq!(mark(Codec::Av1, &AV1), 2);
        assert_eq!(mark(Codec::Av1, &[]), 0);
    }

    #[test]
    fn a_containers_setup_becomes_the_streams_own() {
        let avc = [1, 77, 0, 40, 0xFF, 0xE1, 0, 2, 0x67, 5, 1, 0, 1, 0x68];
        assert_eq!(
            opening(Codec::H264, &avc).expect("read"),
            [0, 0, 0, 1, 0x67, 5, 0, 0, 0, 1, 0x68]
        );
        let mut hevc = alloc::vec![1u8; 22];
        hevc.extend([1, 0xA1, 0, 1, 0, 2, 0x42, 1]);
        assert_eq!(
            opening(Codec::Hevc, &hevc).expect("read"),
            [0, 0, 0, 1, 0x42, 1]
        );
        let av1 = [0x81, 4, 0, 0, 0x0A, 1, 0];
        assert_eq!(opening(Codec::Av1, &av1).expect("read"), [0x0A, 1, 0]);
        assert_eq!(opening(Codec::H264, &avc[..9]), None);
        assert_eq!(opening(Codec::H264, &[]), None);
    }
}
