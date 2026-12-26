//! The reader from outside: broken streams, the second field, and a stream's end.

use cibucan_captions::Captions;
use cibucan_captions::ts::{Codec, Pictures};

/// Numbers that look random and are the same on every run.
struct Numbers(u64);

impl Numbers {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, most: u64) -> u64 {
        self.next() % most
    }

    fn byte(&mut self) -> u8 {
        self.next().to_le_bytes()[0]
    }
}

/// An MPEG-2 or an H.264 picture whose captions are `count` pairs of any bytes, marked as pairs that count.
fn picture(numbers: &mut Numbers, codec: Codec, count: u8) -> Vec<u8> {
    let mut block = vec![b'G', b'A', b'9', b'4', 3, 0x40 | count, 0xff];
    for _ in 0..count {
        let mark = 0xfc | numbers.byte() & 3;
        block.extend([mark, numbers.byte(), numbers.byte()]);
    }
    match codec {
        Codec::Mpeg2 => [&[0, 0, 1, 0xb2][..], &block, &[0, 0, 1, 1]].concat(),
        _ => {
            let length = u8::try_from(block.len() + 3).expect("a short message");
            [
                &[0, 0, 1, 6, 4, length, 0xb5, 0, 0x31][..],
                &block,
                &[0x80, 0, 0, 1, 5],
            ]
            .concat()
        }
    }
}

#[test]
fn any_pairs_at_any_time_are_read_without_a_panic() {
    let mut numbers = Numbers(0x2545_f491_4f6c_dd1d);
    let mut said = 0;
    for codec in [Codec::Mpeg2, Codec::H264] {
        let mut captions = Captions::new();
        for _ in 0..60_000 {
            let count = numbers.below(32) as u8;
            let data = picture(&mut numbers, codec, count);
            let time = match numbers.below(50) {
                0 => numbers.next(),
                _ => numbers.below(1 << 33),
            };
            said += captions.picture(codec, time, &data).len();
        }
    }
    assert!(said > 1_000, "{said} changes: the pairs were not read");
}

#[test]
fn any_packets_are_read_without_a_panic() {
    let mut numbers = Numbers(0x9e37_79b9_7f4a_7c15);
    let mut pictures = Pictures::default();
    let mut captions = Captions::new();
    for _ in 0..60_000 {
        let mut packet: Vec<u8> = (0..188).map(|_| numbers.byte()).collect();
        packet[0] = 0x47;
        // Mostly the first table, and the few streams a table of any bytes is likely to name.
        if numbers.below(4) != 0 {
            (packet[1], packet[2]) = (0x40 * (numbers.byte() & 1), numbers.byte() & 3);
        }
        packet.truncate(188 - numbers.below(3) as usize);
        pictures.push(&packet);
        captions.push(&packet);
    }
}

/// `byte` with the bit that makes its ones odd.
fn odd(byte: u8) -> u8 {
    byte | if byte.count_ones().is_multiple_of(2) {
        0x80
    } else {
        0
    }
}

/// An MPEG-2 picture with one pair of a field.
fn one(mark: u8, pair: (u8, u8)) -> Vec<u8> {
    let block = [
        b'G',
        b'A',
        b'9',
        b'4',
        3,
        0x41,
        0xff,
        mark,
        odd(pair.0),
        odd(pair.1),
        0xff,
    ];
    [&[0, 0, 1, 0xb2][..], &block, &[0, 0, 1, 1]].concat()
}

/// What a caption swapped in with a field's `control` says, by whose it is, once the stream has ended.
fn said(mark: u8, control: u8) -> Vec<(String, Vec<String>)> {
    let pairs = [(control, 0x20), (b'H', b'I'), (control, 0x2f)];
    let mut captions = Captions::new();
    let mut said = Vec::new();
    for (n, pair) in pairs.into_iter().enumerate() {
        said.extend(captions.picture(Codec::Mpeg2, n as u64 * 3003, &one(mark, pair)));
    }
    said.extend(captions.finish());
    assert!(captions.finish().is_empty());
    said.into_iter()
        .map(|c| (c.service.to_string(), c.lines))
        .collect()
}

#[test]
fn a_caption_in_the_last_pictures_is_said_at_the_end() {
    assert_eq!(
        said(0xfc, 0x14),
        [("cc1".to_string(), vec!["HI".to_string()])]
    );
}

#[test]
fn the_second_field_has_a_control_code_of_its_own() {
    assert_eq!(
        said(0xfd, 0x15),
        [("cc3".to_string(), vec!["HI".to_string()])]
    );
}

#[test]
fn the_latest_time_there_is_is_a_time() {
    Captions::new().picture(Codec::Mpeg2, u64::MAX, &[]);
}
