//! The caption pairs sent beside one picture.
//!
//! ATSC A/53 puts them in a block marked `GA94`: in MPEG-2 as user data
//! after the picture's header, in H.264 as a message of supplemental
//! information before its slices. The block is the same in both: a count,
//! and for each pair which service it is of and its two bytes.

use crate::ts::Codec;

/// What marks a block of user data as ATSC's, and the kind that is
/// captions.
const ATSC: [u8; 5] = [b'G', b'A', b'9', b'4', 0x03];

/// What a pair is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// CEA-608 as an analogue set would have had it on line 21 of the
    /// first field: the first and second caption services.
    FieldOne,
    /// The same of the second field: the third and fourth services, and
    /// data about the programme between them.
    FieldTwo,
    /// The first two bytes of a packet of the newer captions, CEA-708.
    PacketStart,
    /// Two more bytes of that packet.
    PacketData,
}

/// One pair of bytes sent beside a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pair {
    /// Which captions it is of.
    pub kind: Kind,
    /// The first byte, its parity bit included.
    pub first: u8,
    /// The second, likewise.
    pub second: u8,
}

/// The pairs of the first field in one picture's bytes.
pub fn pairs(codec: Codec, picture: &[u8]) -> Vec<(u8, u8)> {
    let first = |pair: Pair| (pair.kind == Kind::FieldOne).then_some((pair.first, pair.second));
    all(codec, picture).into_iter().filter_map(first).collect()
}

/// Every pair in one picture's bytes, in the order sent.
pub fn all(codec: Codec, picture: &[u8]) -> Vec<Pair> {
    let mut pairs = Vec::new();
    for (code, unit) in units(picture) {
        match codec {
            // User data, before the picture's first slice.
            Codec::Mpeg2 if code == 0xb2 => block(unit, &mut pairs),
            Codec::Mpeg2 if (0x01..=0xaf).contains(&code) => break,
            Codec::H264 => match code & 0x1f {
                6 => messages(&unescaped(unit), &mut pairs),
                // A slice: what describes the picture is behind.
                1 | 5 => break,
                _ => {}
            },
            _ => {}
        }
    }
    pairs
}

/// Each unit of a picture's bytes: the byte after a start code, and what
/// follows it up to the next start code.
fn units(bytes: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    let starts: Vec<usize> = bytes
        .windows(3)
        .enumerate()
        .filter(|(_, window)| *window == [0, 0, 1])
        .map(|(at, _)| at + 3)
        .collect();
    let ends = starts.iter().skip(1).map(|next| next - 3);
    let ends: Vec<usize> = ends.chain(core::iter::once(bytes.len())).collect();
    starts
        .into_iter()
        .zip(ends)
        .filter_map(move |(from, to)| Some((*bytes.get(from)?, bytes.get(from + 1..to)?)))
}

/// A unit of H.264 as it was before the bytes that keep a start code
/// from appearing by accident were put in.
fn unescaped(unit: &[u8]) -> Vec<u8> {
    let mut plain = Vec::with_capacity(unit.len());
    let mut zeros = 0;
    for &byte in unit {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        plain.push(byte);
    }
    plain
}

/// Reads the messages of one unit of supplemental information for the
/// one that is ATSC's captions.
fn messages(mut unit: &[u8], pairs: &mut Vec<Pair>) {
    // A kind and a length, each as many 255s as it takes and a last byte.
    fn number(unit: &mut &[u8]) -> Option<usize> {
        let mut total = 0;
        loop {
            let (&byte, rest) = unit.split_first()?;
            *unit = rest;
            total += usize::from(byte);
            if byte != 0xff {
                return Some(total);
            }
        }
    }
    while unit.len() > 2 {
        let (Some(kind), Some(length)) = (number(&mut unit), number(&mut unit)) else {
            return;
        };
        let Some(message) = unit.get(..length) else {
            return;
        };
        unit = &unit[length..];
        // Registered user data, from the United States (0xb5), by ATSC
        // (0x0031).
        if kind == 4 && message.starts_with(&[0xb5, 0x00, 0x31]) {
            block(&message[3..], pairs);
        }
    }
}

/// Reads ATSC's block: the mark, how many pairs, a byte to pass over,
/// and the pairs.
fn block(block: &[u8], pairs: &mut Vec<Pair>) {
    let Some(data) = block.strip_prefix(&ATSC) else {
        return;
    };
    let Some((&said, rest)) = data.split_first() else {
        return;
    };
    // Whether there are pairs to read at all, and how many.
    if said & 0x40 == 0 {
        return;
    }
    let count = usize::from(said & 0x1f);
    let (triples, _) = rest.get(1..).unwrap_or_default().as_chunks::<3>();
    for pair in triples.iter().take(count) {
        // One marked as not valid is room kept for a pair, not a pair.
        if pair[0] & 0x04 == 0 {
            continue;
        }
        let kind = match pair[0] & 0x03 {
            0 => Kind::FieldOne,
            1 => Kind::FieldTwo,
            2 => Kind::PacketData,
            _ => Kind::PacketStart,
        };
        pairs.push(Pair {
            kind,
            first: pair[1],
            second: pair[2],
        });
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// ATSC's block of these first-field pairs, with one pair of the
    /// second field among them.
    pub(crate) fn atsc(pairs: &[(u8, u8)]) -> Vec<u8> {
        let mut block = ATSC.to_vec();
        block.extend([0x40 | (pairs.len() as u8 + 1), 0xff]);
        block.extend([0xfd, 0x80, 0x80]);
        for (first, second) in pairs {
            block.extend([0xfc, *first, *second]);
        }
        block.push(0xff);
        block
    }

    /// ATSC's block of pairs of any kind, each as it is marked: `0xfc`
    /// and `0xfd` the two fields, `0xff` and `0xfe` a packet's start and
    /// the rest of it.
    pub(crate) fn atsc_of(pairs: &[(u8, u8, u8)]) -> Vec<u8> {
        let mut block = ATSC.to_vec();
        block.extend([0x40 | pairs.len() as u8, 0xff]);
        for (mark, first, second) in pairs {
            block.extend([*mark, *first, *second]);
        }
        block.push(0xff);
        block
    }

    /// An MPEG-2 picture with pairs of any kind.
    pub(crate) fn mpeg2_of(pairs: &[(u8, u8, u8)]) -> Vec<u8> {
        let mut picture = vec![0, 0, 1, 0x00, 0x00, 0x0f, 0xff, 0xf8];
        picture.extend([0, 0, 1, 0xb2]);
        picture.extend(atsc_of(pairs));
        picture.extend([0, 0, 1, 0x01, 0x12, 0x34]);
        picture
    }

    /// An MPEG-2 picture with these pairs: its header, the user data,
    /// and a slice.
    pub(crate) fn mpeg2(pairs: &[(u8, u8)]) -> Vec<u8> {
        let mut picture = vec![0, 0, 1, 0x00, 0x00, 0x0f, 0xff, 0xf8];
        picture.extend([0, 0, 1, 0xb2]);
        picture.extend(atsc(pairs));
        picture.extend([0, 0, 1, 0x01, 0x12, 0x34]);
        picture
    }

    #[test]
    fn the_first_fields_pairs_are_read_from_an_mpeg2_pictures_user_data() {
        let picture = mpeg2(&[(0x94, 0x2c), (0xc8, 0xe9)]);
        assert_eq!(pairs(Codec::Mpeg2, &picture), [(0x94, 0x2c), (0xc8, 0xe9)]);
        // User data that is not ATSC's, and what comes after a slice.
        let mut other = vec![0, 0, 1, 0xb2, b'D', b'T', b'G', b'1', 0x41];
        other.extend([0, 0, 1, 0x01, 0x00]);
        other.extend([0, 0, 1, 0xb2]);
        other.extend(atsc(&[(0x94, 0x2c)]));
        assert!(pairs(Codec::Mpeg2, &other).is_empty());
        // A block that says it has no pairs.
        let mut none = vec![0, 0, 1, 0xb2];
        none.extend(ATSC);
        none.extend([0x01, 0xff, 0xfc, 0x94, 0x2c]);
        assert!(pairs(Codec::Mpeg2, &none).is_empty());
    }

    #[test]
    fn every_pair_is_read_with_what_it_is_of_and_room_kept_for_one_is_not() {
        let picture = mpeg2_of(&[
            (0xfc, 0x94, 0x2c),
            (0xfd, 0x15, 0x2c),
            (0xff, 0x03, 0x21),
            (0xfe, 0x41, 0x42),
            (0xfa, 0x00, 0x00),
        ]);
        let read: Vec<(Kind, u8, u8)> = all(Codec::Mpeg2, &picture)
            .into_iter()
            .map(|pair| (pair.kind, pair.first, pair.second))
            .collect();
        assert_eq!(
            read,
            [
                (Kind::FieldOne, 0x94, 0x2c),
                (Kind::FieldTwo, 0x15, 0x2c),
                (Kind::PacketStart, 0x03, 0x21),
                (Kind::PacketData, 0x41, 0x42),
            ]
        );
    }

    #[test]
    fn they_are_read_from_an_h264_pictures_message_too() {
        // A message of another kind, then ATSC's, in one unit. The first
        // has two zeros and a one in it, which are sent with a 3 between
        // so that they are not taken for the start of a unit.
        let mut message = vec![0xb5, 0x00, 0x31];
        message.extend(atsc(&[(0x94, 0x20), (0x80, 0x80)]));
        let mut unit = vec![0x06, 0x01, 0x03, 0x00, 0x00, 0x01, 0x04];
        unit.push(message.len() as u8);
        unit.extend(&message);
        unit.push(0x80);
        let mut escaped = Vec::new();
        let mut zeros = 0;
        for byte in unit {
            if zeros >= 2 && byte <= 3 {
                escaped.push(3);
                zeros = 0;
            }
            zeros = if byte == 0 { zeros + 1 } else { 0 };
            escaped.push(byte);
        }
        let mut picture = vec![0, 0, 1, 0x09, 0xf0, 0, 0, 1];
        picture.extend(escaped);
        picture.extend([0, 0, 1, 0x65, 0x88]);
        assert_eq!(pairs(Codec::H264, &picture), [(0x94, 0x20), (0x80, 0x80)]);
        // What comes after a slice is not looked at.
        let mut late = vec![0, 0, 1, 0x41, 0x9a, 0, 0, 1];
        late.extend([0x06, 0x04, message.len() as u8]);
        late.extend(&message);
        assert!(pairs(Codec::H264, &late).is_empty());
    }
}
