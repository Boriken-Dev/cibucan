//! The pictures of a transport stream, as far as captions need them.
//!
//! A transport stream is packets of 188 bytes, each of one numbered
//! stream. Two tables say which number is the first program's picture
//! and how it is coded. A picture arrives as a run of that stream's
//! packets, the first of which says when the picture is shown; what
//! describes a picture, captions among it, comes before the picture
//! itself, so only the start of each is kept.

const PACKET: usize = 188;
const SYNC: u8 = 0x47;
/// How much of a picture is kept: what comes before its slices, with
/// room to spare.
const HEAD: usize = 16 * 1024;

/// How a picture is coded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Codec {
    /// MPEG-2 video.
    Mpeg2,
    /// H.264, as a stream of NAL units.
    H264,
}

/// The start of one picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    /// How it is coded.
    pub codec: Codec,
    /// When it is shown: ninetieths of a millisecond on the stream's
    /// clock. The picture before's, for one that does not say.
    pub time_90k: u64,
    /// What comes before its slices, as the stream has it.
    pub data: Vec<u8>,
}

/// Follows a transport stream for its first program's pictures.
#[derive(Debug, Default)]
pub struct Pictures {
    /// The end of what was pushed last, when it was not a whole packet.
    rest: Vec<u8>,
    /// What came of the two tables, each until it is whole.
    programs: Vec<u8>,
    streams: Vec<u8>,
    map: Option<u16>,
    video: Option<(u16, Codec)>,
    open: Option<Picture>,
    time: u64,
}

/// A packet's payload: what follows its header, and its adaptation
/// field when it has one. `None` for a packet with none.
fn payload(packet: &[u8]) -> Option<&[u8]> {
    match packet[3] & 0x30 {
        0x10 => packet.get(4..),
        0x30 => packet.get(5 + usize::from(packet[4])..),
        _ => None,
    }
}

/// Takes the next `payload` of a table's stream, with what `held` has of
/// a section begun before it, and answers the sections that end in it,
/// each without its checksum.
fn sections(held: &mut Vec<u8>, starts: bool, payload: &[u8]) -> Vec<Vec<u8>> {
    // Where one starts, the end of the one before comes first.
    let (end, start) = match payload.split_first() {
        Some((before, rest)) if starts => rest
            .split_at_checked(usize::from(*before))
            .unwrap_or_default(),
        _ => (payload, &[][..]),
    };
    let mut whole = Vec::new();
    if !held.is_empty() {
        whole.extend(section(held, end));
    }
    if starts {
        held.clear();
        whole.extend(section(held, start));
    }
    whole
}

/// The section `held` begins with, once `more` completes it.
fn section(held: &mut Vec<u8>, more: &[u8]) -> Option<Vec<u8>> {
    held.extend_from_slice(more);
    let length = usize::from(*held.get(1)? & 0x0f) << 8 | usize::from(*held.get(2)?);
    if held.len() < 3 + length {
        return None;
    }
    held.truncate((3 + length).saturating_sub(4));
    Some(core::mem::take(held))
}

impl Pictures {
    /// Takes the next bytes of the stream, cut anywhere, and answers the
    /// pictures they complete.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Picture> {
        let mut done = Vec::new();
        let mut stream = core::mem::take(&mut self.rest);
        stream.extend_from_slice(bytes);
        let mut at = 0;
        while stream.len() - at >= PACKET {
            // Out of step: on to the next byte that could begin a packet.
            if stream[at] != SYNC {
                at += 1;
                continue;
            }
            self.packet(&stream[at..at + PACKET], &mut done);
            at += PACKET;
        }
        self.rest = stream.split_off(at);
        done
    }

    /// The picture still open, once the stream has ended.
    pub fn finish(&mut self) -> Option<Picture> {
        self.open.take()
    }

    /// The first program that is not the network's own table.
    fn program(&mut self, listed: &[u8]) {
        let (listed, _) = listed.get(8..).unwrap_or_default().as_chunks::<4>();
        let first = listed.iter().find(|entry| entry[0] != 0 || entry[1] != 0);
        let map = first.map(|entry| u16::from(entry[2] & 0x1f) << 8 | u16::from(entry[3]));
        if map.is_some() && map != self.map {
            self.map = map;
            self.streams.clear();
        }
    }

    fn packet(&mut self, packet: &[u8], done: &mut Vec<Picture>) {
        let pid = u16::from(packet[1] & 0x1f) << 8 | u16::from(packet[2]);
        let starts = packet[1] & 0x40 != 0;
        if pid == 0 {
            for section in sections(&mut self.programs, starts, payload(packet).unwrap_or(&[])) {
                self.program(&section);
            }
        } else if Some(pid) == self.map {
            for section in sections(&mut self.streams, starts, payload(packet).unwrap_or(&[])) {
                if let Some(found) = picture_stream(&section) {
                    if self.video != Some(found) {
                        self.open = None;
                    }
                    self.video = Some(found);
                }
            }
        } else if let Some((video, codec)) = self.video
            && pid == video
        {
            let Some(payload) = payload(packet) else {
                return;
            };
            if !starts {
                if let Some(open) = &mut self.open {
                    let room = HEAD.saturating_sub(open.data.len());
                    open.data
                        .extend_from_slice(&payload[..payload.len().min(room)]);
                }
                return;
            }
            done.extend(self.open.take());
            // A picture's packets begin with a header of their own.
            if payload.len() < 9 || payload[..3] != [0, 0, 1] {
                return;
            }
            if payload[7] & 0x80 != 0 && payload.len() >= 14 {
                self.time = u64::from(payload[9] >> 1 & 0x07) << 30
                    | u64::from(payload[10]) << 22
                    | u64::from(payload[11] >> 1) << 15
                    | u64::from(payload[12]) << 7
                    | u64::from(payload[13] >> 1);
            }
            let data = payload
                .get(9 + usize::from(payload[8])..)
                .unwrap_or_default();
            self.open = Some(Picture {
                codec,
                time_90k: self.time,
                data: data.to_vec(),
            });
        }
    }
}

/// The first stream of a program's map that is a picture this reads.
fn picture_stream(map: &[u8]) -> Option<(u16, Codec)> {
    let described = usize::from(*map.get(10)? & 0x0f) << 8 | usize::from(*map.get(11)?);
    let mut streams = map.get(12 + described..)?;
    while streams.len() >= 5 {
        let pid = u16::from(streams[1] & 0x1f) << 8 | u16::from(streams[2]);
        let described = usize::from(streams[3] & 0x0f) << 8 | usize::from(streams[4]);
        match streams[0] {
            0x02 => return Some((pid, Codec::Mpeg2)),
            0x1b => return Some((pid, Codec::H264)),
            _ => {}
        }
        streams = streams.get(5 + described..)?;
    }
    None
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// One packet of stream `pid` holding `payload`, padded to size by an
    /// adaptation field; `starts` says something begins in it.
    pub(crate) fn packet(pid: u16, starts: bool, payload: &[u8]) -> Vec<u8> {
        assert!(payload.len() <= PACKET - 4);
        let mut packet = vec![
            SYNC,
            (pid >> 8) as u8 & 0x1f | if starts { 0x40 } else { 0 },
            pid as u8,
            0x10,
        ];
        let stuffing = PACKET - 4 - payload.len();
        if stuffing > 0 {
            packet[3] = 0x30;
            packet.push((stuffing - 1) as u8);
            if stuffing > 1 {
                packet.push(0x00);
                packet.resize(4 + stuffing, 0xff);
            }
        }
        packet.extend_from_slice(payload);
        packet
    }

    /// The two tables of a stream whose one program has its picture on
    /// stream `video`, coded as `kind` says.
    pub(crate) fn tables(video: u16, kind: u8) -> Vec<u8> {
        let association = [
            0, 0x00, 0xb0, 13, 0, 1, 0xc1, 0, 0, 0, 1, 0xe0, 0x20, 0, 0, 0, 0,
        ];
        let high = 0xe0 | (video >> 8) as u8;
        #[rustfmt::skip]
        let map = [
            0, 0x02, 0xb0, 23, 0, 1, 0xc1, 0, 0, high, video as u8, 0xf0, 0,
            0x81, 0xe1, 0x01, 0xf0, 0,
            kind, high, video as u8, 0xf0, 0,
            0, 0, 0, 0,
        ];
        [packet(0, true, &association), packet(0x20, true, &map)].concat()
    }

    /// One picture's packets: a header that says when it is shown, and
    /// `data`, over as many packets as it takes.
    pub(crate) fn pictured(pid: u16, time_90k: u64, data: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0, 0, 1, 0xe0, 0, 0, 0x80, 0x80, 5];
        bytes.extend([
            0x21 | ((time_90k >> 29) as u8 & 0x0e),
            (time_90k >> 22) as u8,
            0x01 | ((time_90k >> 14) as u8 & 0xfe),
            (time_90k >> 7) as u8,
            0x01 | ((time_90k << 1) as u8 & 0xfe),
        ]);
        bytes.extend_from_slice(data);
        let mut packets = Vec::new();
        for (index, piece) in bytes.chunks(PACKET - 4).enumerate() {
            packets.extend(packet(pid, index == 0, piece));
        }
        packets
    }

    #[test]
    fn a_picture_is_what_its_streams_packets_hold_between_two_starts() {
        let mut stream = tables(0x101, 0x02);
        let long: Vec<u8> = (0..400u16).map(|n| n as u8).collect();
        stream.extend(pictured(0x101, 900_000, &long));
        // A packet of another stream in the middle of nothing.
        stream.extend(packet(0x102, true, &[1, 2, 3]));
        stream.extend(pictured(0x101, 903_003, b"second"));
        stream.extend(pictured(0x101, 906_006, b"third"));
        let mut pictures = Pictures::default();
        // Cut anywhere, and with a byte of something else before it.
        let mut found = pictures.push(&[0x00]);
        for piece in stream.chunks(131) {
            found.extend(pictures.push(piece));
        }
        // The third is not over until something starts after it.
        assert_eq!(found.len(), 2);
        assert_eq!(
            (found[0].codec, found[0].time_90k, &found[0].data),
            (Codec::Mpeg2, 900_000, &long)
        );
        assert_eq!(
            (found[1].time_90k, found[1].data.as_slice()),
            (903_003, b"second".as_slice())
        );
    }

    #[test]
    fn a_table_longer_than_a_packet_is_read_when_it_is_whole() {
        // Sound described at length comes before the picture.
        let mut map = vec![0x02, 0, 0, 0, 1, 0xc1, 0, 0, 0xe1, 0x01, 0xf0, 0];
        map.extend([0x81, 0xe1, 0x02, 0xf0, 200]);
        map.extend([0u8; 200]);
        map.extend([0x02, 0xe1, 0x01, 0xf0, 0, 0, 0, 0, 0]);
        map[1] = 0xb0;
        map[2] = (map.len() - 3) as u8;
        let (first, last) = map.split_at(150);
        let mut stream = tables(0x101, 0x02)[..PACKET].to_vec();
        stream.extend(packet(0x20, true, &[&[0], first].concat()));
        stream.extend(packet(0x20, false, last));
        stream.extend(pictured(0x101, 900_000, b"first"));
        // The same again, its end in the packet the next one starts in.
        let next = [&[last.len() as u8], last, &map[..20]].concat();
        stream.extend(packet(0x20, true, &[&[0], first].concat()));
        stream.extend(packet(0x20, true, &next));
        stream.extend(pictured(0x101, 903_003, b"second"));
        let found = Pictures::default().push(&stream);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].time_90k, &found[0].data[..]),
            (900_000, &b"first"[..])
        );
    }

    #[test]
    fn only_the_start_of_a_picture_is_kept_and_only_a_picture_this_reads() {
        let mut pictures = Pictures::default();
        let mut stream = tables(0x101, 0x1b);
        stream.extend(pictured(0x101, 1, &vec![7u8; HEAD + 5000]));
        stream.extend(pictured(0x101, 2, b"x"));
        let found = pictures.push(&stream);
        assert_eq!((found[0].codec, found[0].data.len()), (Codec::H264, HEAD));
        // A program whose picture is coded some other way has none.
        let mut pictures = Pictures::default();
        let mut stream = tables(0x101, 0x24);
        stream.extend(pictured(0x101, 1, b"a"));
        stream.extend(pictured(0x101, 2, b"b"));
        assert!(pictures.push(&stream).is_empty());
    }
}
