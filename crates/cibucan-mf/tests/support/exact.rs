//! Streams written here bit by bit, whose pictures are carried as plain samples: what a decoder gives for one is
//! exactly its source, at 8 and at 10 bits, and its headers say what a test wants said.
#![allow(dead_code)]

use super::Packet;

/// What a stream states of its colour: full range or not, then the code points of its primaries, transfer and
/// matrix.
pub type Colour = Option<(bool, Option<(u32, u32, u32)>)>;

/// A stream of plain samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exact {
    /// `h264` or `hevc`.
    pub codec: &'static str,
    /// The size coded, whole blocks of 16.
    pub coded: (u32, u32),
    /// The part shown: left, top, width, height, all even.
    pub shown: (u32, u32, u32, u32),
    pub ten_bits: bool,
    pub colour: Colour,
    pub pixel_aspect: Option<(u32, u32)>,
}

impl Exact {
    pub fn new(codec: &'static str, width: u32, height: u32) -> Exact {
        Exact {
            codec,
            coded: (width.next_multiple_of(16), height.next_multiple_of(16)),
            shown: (0, 0, width, height),
            ten_bits: false,
            colour: None,
            pixel_aspect: None,
        }
    }

    /// The bits a sample is, and the bits one of light and one of colour are carried in. A driver may give a coded picture no more room than the
    /// picture it decodes to, and drop a larger one in silence: plain samples alone would be larger.
    fn depths(&self) -> (u32, u32, u32) {
        match (self.ten_bits, self.codec) {
            (true, _) => (10, 9, 5),
            (false, "hevc") => (8, 6, 6),
            (false, _) => (8, 8, 8),
        }
    }

    /// The coded picture numbered `at`: light, then pairs of colour. Every other row of blocks of an H.264 one is
    /// grey, to the same end as [`depths`](Exact::depths).
    pub fn coded_picture(&self, at: usize) -> Vec<u16> {
        let (width, height) = (self.coded.0 as usize, self.coded.1 as usize);
        let (depth, light, colour) = self.depths();
        (0..width * height * 3 / 2)
            .map(|sample| {
                let (x, y) = (sample % width, sample / width);
                let block = if y < height { y / 16 } else { (y - height) / 8 };
                if self.codec == "h264" && block % 2 == 1 {
                    return 128;
                }
                let value = (x * 7 + y * 13 + at * 31 + (x * y) / 5) % (1 << depth);
                let lost = depth - if y < height { light } else { colour };
                (value >> lost << lost) as u16
            })
            .collect()
    }

    /// The part of it that is shown.
    pub fn shown_picture(&self, at: usize) -> Vec<u16> {
        let whole = self.coded_picture(at);
        let (left, top, width, height) = self.shown;
        cut(&whole, self.coded, (left, top, width, height))
    }

    /// `count` coded pictures from the one numbered `first`, each one a decoder can begin at.
    pub fn packets(&self, first: usize, count: usize) -> Vec<Packet> {
        (first..first + count)
            .map(|at| Packet {
                bytes: if self.codec == "h264" {
                    self.h264(at)
                } else {
                    self.hevc(at)
                },
                start: at as i64,
                order: at as i64,
                begins: true,
            })
            .collect()
    }

    fn shape_and_colour(&self, bits: &mut Bits) {
        match self.pixel_aspect {
            Some((width, height)) => bits.put(1, 1).put(255, 8).put(width, 16).put(height, 16),
            None => bits.put(0, 1),
        };
        bits.put(0, 1);
        match self.colour {
            Some((full, points)) => {
                bits.put(1, 1).put(5, 3).put(full.into(), 1);
                match points {
                    Some((a, b, c)) => bits.put(1, 1).put(a, 8).put(b, 8).put(c, 8),
                    None => bits.put(0, 1),
                };
            }
            None => {
                bits.put(0, 1);
            }
        }
    }

    fn crop(&self, bits: &mut Bits) {
        let (left, top, width, height) = self.shown;
        if (left, top, width, height) == (0, 0, self.coded.0, self.coded.1) {
            bits.put(0, 1);
            return;
        }
        let right = self.coded.0 - left - width;
        let bottom = self.coded.1 - top - height;
        bits.put(1, 1)
            .golomb(left / 2)
            .golomb(right / 2)
            .golomb(top / 2)
            .golomb(bottom / 2);
    }

    /// The samples of one block of 16: light, then each colour apart, as both codecs carry them.
    fn block(&self, picture: &[u16], across: usize, down: usize, bits: &mut Bits) {
        let (width, height) = (self.coded.0 as usize, self.coded.1 as usize);
        let (depth, light, colours) = self.depths();
        let sample = |at: usize, carried| u32::from(picture[at]) >> (depth - carried);
        for y in down * 16..down * 16 + 16 {
            for x in across * 16..across * 16 + 16 {
                bits.put(sample(y * width + x, light), light);
            }
        }
        for colour in 0..2 {
            for y in down * 8..down * 8 + 8 {
                for x in across * 8..across * 8 + 8 {
                    let at = (height + y) * width + x * 2 + colour;
                    bits.put(sample(at, colours), colours);
                }
            }
        }
    }

    fn h264(&self, at: usize) -> Vec<u8> {
        let (across, down) = (self.coded.0 / 16, self.coded.1 / 16);
        let mut set = Bits::default();
        set.put(77, 8).put(0, 8).put(51, 8).golomb(0);
        // No frame number to speak of, pictures shown as they come, one of them kept.
        set.golomb(0).golomb(2).golomb(1).put(0, 1);
        set.golomb(across - 1).golomb(down - 1).put(1, 1).put(1, 1);
        self.crop(&mut set);
        set.put(1, 1);
        self.shape_and_colour(&mut set);
        set.put(0, 5).put(1, 1).put(1, 1).golomb(0).golomb(0);
        set.golomb(10).golomb(10).golomb(0).golomb(1).end();
        let mut picture_set = Bits::default();
        picture_set.golomb(0).golomb(0).put(0, 2).golomb(0);
        picture_set
            .golomb(0)
            .golomb(0)
            .put(0, 3)
            .golomb(0)
            .golomb(0);
        picture_set.golomb(0).put(0b100, 3).end();

        let picture = self.coded_picture(at);
        let mut out = [unit(&[0x67], set), unit(&[0x68], picture_set)].concat();
        for y in 0..down as usize {
            let mut slice = Bits::default();
            slice
                .golomb(y as u32 * across)
                .golomb(7)
                .golomb(0)
                .put(0, 4);
            slice.golomb((at % 2) as u32).put(0, 2).golomb(0).golomb(1);
            for x in 0..across as usize {
                if y % 2 == 0 {
                    slice.golomb(25).align();
                    self.block(&picture, x, y, &mut slice);
                } else {
                    // Its neighbours are of another slice: their mean is taken for grey.
                    slice.golomb(3).golomb(0).golomb(0).put(1, 1);
                }
            }
            slice.end();
            out.extend(unit(&[0x65], slice));
        }
        out
    }

    fn level(&self, bits: &mut Bits) {
        let profile = if self.ten_bits { 2 } else { 1 };
        bits.put(0, 3).put(profile, 5);
        for at in 0..32 {
            let main = !self.ten_bits && (at == 1 || at == 2);
            bits.put((at == profile || main).into(), 1);
        }
        // Progressive pictures only.
        bits.put(0b1001, 4).put(0, 32).put(0, 12).put(153, 8);
    }

    fn hevc(&self, at: usize) -> Vec<u8> {
        let mut video = Bits::default();
        video.put(0, 4).put(0b11, 2).put(0, 6).put(0, 3).put(1, 1);
        video.put(0xFFFF, 16);
        self.level(&mut video);
        video.put(1, 1).golomb(0).golomb(0).golomb(0);
        video.put(0, 6).golomb(0).put(0, 2).end();

        let (depth, light, colour) = self.depths();
        let mut set = Bits::default();
        set.put(0, 4).put(0, 3).put(1, 1);
        self.level(&mut set);
        set.golomb(0).golomb(1);
        set.golomb(self.coded.0).golomb(self.coded.1);
        self.crop(&mut set);
        set.golomb(depth - 8).golomb(depth - 8).golomb(0);
        set.put(1, 1).golomb(0).golomb(0).golomb(0);
        // Blocks of 16 and nothing larger or smaller, whole ones carried as plain samples.
        set.golomb(1)
            .golomb(0)
            .golomb(0)
            .golomb(2)
            .golomb(0)
            .golomb(0);
        set.put(0, 3);
        set.put(1, 1).put(light - 1, 4).put(colour - 1, 4);
        set.golomb(1).golomb(0).put(1, 1);
        set.golomb(0).put(0, 3).put(1, 1);
        self.shape_and_colour(&mut set);
        set.put(0, 1)
            .put(0, 3)
            .put(0, 1)
            .put(0, 1)
            .put(0, 1)
            .put(0, 1)
            .end();

        let mut picture_set = Bits::default();
        picture_set
            .golomb(0)
            .golomb(0)
            .put(0, 7)
            .golomb(0)
            .golomb(0);
        picture_set.golomb(0).put(0, 3).golomb(0).golomb(0);
        picture_set
            .put(0, 7)
            .put(0b101, 3)
            .put(0, 2)
            .golomb(0)
            .put(0, 2)
            .end();

        let mut slice = Bits::default();
        slice
            .put(1, 1)
            .put(0, 1)
            .golomb(0)
            .golomb(2)
            .golomb(0)
            .end();
        let picture = self.coded_picture(at);
        let (across, down) = (self.coded.0 as usize / 16, self.coded.1 as usize / 16);
        let mut state = 0;
        for block in 0..across * down {
            let mut coder = Coder::new(&mut slice, if block == 0 { 510 } else { 508 });
            coder.likely(&mut state);
            coder.last();
            slice.align();
            self.block(&picture, block % across, block / across, &mut slice);
        }
        let mut coder = Coder::new(&mut slice, 510);
        coder.last();
        slice.align();
        [
            unit(&[0x40, 1], video),
            unit(&[0x42, 1], set),
            unit(&[0x44, 1], picture_set),
            unit(&[0x26, 1], slice),
        ]
        .concat()
    }
}

/// The part `shown` of a picture of `coded` samples, from an even place. Of an odd size, its colour has the pair and
/// the row that its last column and row share with what is outside it.
pub fn cut<T: Copy>(whole: &[T], coded: (u32, u32), shown: (u32, u32, u32, u32)) -> Vec<T> {
    let (width, height) = (coded.0 as usize, coded.1 as usize);
    let (left, top) = (shown.0 as usize, shown.1 as usize);
    let (across, down) = (shown.2 as usize, shown.3 as usize);
    let light = (top..top + down).map(|y| (y * width, across));
    let pairs = across.next_multiple_of(2);
    let colour = (top / 2..(top + down).div_ceil(2)).map(|y| ((height + y) * width, pairs));
    light
        .chain(colour)
        .flat_map(|(row, across)| whole[row + left..row + left + across].iter().copied())
        .collect()
}

/// A stream as MP4 and Matroska carry it: its setup apart in `avcC`, each unit after four bytes of length.
pub fn boxed_h264(packets: &[Packet]) -> (Vec<u8>, Vec<Packet>) {
    let mut setup = vec![1, 77, 0, 51, 0xFF];
    let mut out = Vec::new();
    for packet in packets {
        let units = split(&packet.bytes);
        if setup.len() == 5 {
            for (kind, mark) in [(7, 0xE1), (8, 1)] {
                let set = units.iter().find(|unit| unit[0] & 0x1F == kind);
                let set = set.expect("parameter sets in the first packet");
                setup.push(mark);
                setup.extend((set.len() as u16).to_be_bytes());
                setup.extend(set);
            }
        }
        let mut bytes = Vec::new();
        for unit in units.iter().filter(|unit| !matches!(unit[0] & 0x1F, 7 | 8)) {
            bytes.extend((unit.len() as u32).to_be_bytes());
            bytes.extend(unit);
        }
        out.push(Packet {
            bytes,
            ..packet.clone()
        });
    }
    (setup, out)
}

fn split(stream: &[u8]) -> Vec<Vec<u8>> {
    let mut starts: Vec<usize> = (0..stream.len().saturating_sub(2))
        .filter(|at| stream[*at..*at + 3] == [0, 0, 1])
        .collect();
    starts.push(stream.len() + 3);
    starts
        .windows(2)
        .map(|pair| {
            let mut end = (pair[1]).min(stream.len());
            // A code may be of four bytes: its first is no part of the unit before.
            while pair[1] <= stream.len() && stream[end - 1] == 0 {
                end -= 1;
            }
            stream[pair[0] + 3..end].to_vec()
        })
        .collect()
}

/// A unit after a start code, with a `03` wherever its bytes would look like one.
fn unit(head: &[u8], bits: Bits) -> Vec<u8> {
    let mut out = vec![0, 0, 0, 1];
    out.extend_from_slice(head);
    let mut zeros = 0;
    for byte in bits.bytes {
        if zeros >= 2 && byte <= 3 {
            out.push(3);
            zeros = 0;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        out.push(byte);
    }
    out
}

/// Bits written most significant first.
#[derive(Debug, Default)]
struct Bits {
    bytes: Vec<u8>,
    used: u32,
}

impl Bits {
    fn put(&mut self, value: u32, count: u32) -> &mut Bits {
        if self.used == 0 && count == 8 {
            self.bytes.push(value as u8);
            return self;
        }
        for at in (0..count).rev() {
            if self.used == 0 {
                self.bytes.push(0);
            }
            let bit = ((value >> at) & 1) as u8;
            *self.bytes.last_mut().expect("just pushed") |= bit << (7 - self.used);
            self.used = (self.used + 1) % 8;
        }
        self
    }

    /// An Exp-Golomb number; a signed one of 0 is written alike.
    fn golomb(&mut self, value: u32) -> &mut Bits {
        let len = (value + 1).ilog2();
        self.put(0, len).put(value + 1, len + 1)
    }

    fn align(&mut self) -> &mut Bits {
        self.used = 0;
        self
    }

    /// The bit that ends a unit, and nothing up to a whole byte.
    fn end(&mut self) -> &mut Bits {
        self.put(1, 1).align()
    }
}

/// HEVC's arithmetic coder (9.3.4 of ITU-T H.265), as much of it as blocks of plain samples need: one kind of
/// decision that always falls the likely way, and the decision that ends a run.
struct Coder<'a> {
    out: &'a mut Bits,
    low: u32,
    range: u32,
    first: bool,
    waiting: u32,
}

/// The range of the unlikely answer in each state, for the widest quarter of ranges, which is the only one met here:
/// the last column of table 9-46.
const UNLIKELY: [u32; 63] = [
    240, 227, 216, 205, 195, 185, 175, 166, 158, 150, 142, 135, 128, 122, 116, 110, 104, 99, 94,
    89, 85, 80, 76, 72, 69, 65, 62, 59, 56, 53, 50, 48, 45, 43, 41, 39, 37, 35, 33, 31, 30, 28, 27,
    25, 24, 23, 22, 21, 20, 19, 18, 17, 16, 15, 14, 14, 13, 12, 12, 11, 11, 10, 9,
];

impl<'a> Coder<'a> {
    /// `range`: 510, or 508 where an answer that a run goes on was coded before anything else, which writes nothing.
    fn new(out: &'a mut Bits, range: u32) -> Coder<'a> {
        Coder {
            out,
            low: 0,
            range,
            first: true,
            waiting: 0,
        }
    }

    fn bit(&mut self, bit: u32) {
        if self.first {
            self.first = false;
        } else {
            self.out.put(bit, 1);
        }
        while self.waiting > 0 {
            self.out.put(1 - bit, 1);
            self.waiting -= 1;
        }
    }

    fn settle(&mut self) {
        while self.range < 256 {
            if self.low < 256 {
                self.bit(0);
            } else if self.low >= 512 {
                self.low -= 512;
                self.bit(1);
            } else {
                self.low -= 256;
                self.waiting += 1;
            }
            self.range <<= 1;
            self.low <<= 1;
        }
    }

    fn likely(&mut self, state: &mut usize) {
        self.range -= UNLIKELY[*state];
        *state = (*state + 1).min(62);
        self.settle();
    }

    /// The answer that ends a run, and all there is to write after it.
    fn last(&mut self) {
        self.range -= 2;
        self.low += self.range;
        self.range = 2;
        self.settle();
        self.bit((self.low >> 9) & 1);
        self.out.put(((self.low >> 7) & 3) | 1, 2);
    }
}
