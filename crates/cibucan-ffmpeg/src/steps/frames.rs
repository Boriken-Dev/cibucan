//! What a worker that runs `split` to `cues` writes on its standard output in place of a container's bytes: frames,
//! each a byte for its kind, the length of its body as 4 bytes, little-endian, and the body in guatiao's wire
//! encoding:
//!
//! | kind | body | at most |
//! | --- | --- | --- |
//! | 1, a description | the [`CueDescription`] of the units that follow | 16 MiB |
//! | 2, a unit | `at`, `length`, `order`, `flags`, and `part`, the bytes of its part 0 | 80 MiB |
//! | 3, a failure | `status` and `why`, said by a worker that could not go on; nothing follows it | 64 KiB |
//!
//! A unit's part 0 is a screen. Its pictures hold 8192 by 8192 pixels in all at most ([`crate::raw::subtitles::SIDE`]),
//! one byte each before compression, and PNG adds under a hundredth to that at worst; its text is a few MiB at most.
//! A description holds a container's title and language. The host trusts none of it: a kind it does not know, or a
//! length over its kind's most, is refused before anything of the body is read or held.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use std::io::{self, Read, Write};

use cibucan::guatiao::library::ProviderError;
use cibucan::guatiao::value::wire;
use cibucan::guatiao::{Bytes, Map, Status};
use cibucan::unit::{Unit, flags, unit_of_vec};
use cibucan_media::cues::CueDescription;
use cibucan_media::guatiao::{FromValue, ToValue};

pub(super) const DESCRIPTION: u8 = 1;
pub(super) const UNIT: u8 = 2;
pub(super) const FAILURE: u8 = 3;

/// The kind's byte and the body's length.
const HEADER: usize = 5;

/// The most bytes of a body of `kind`; `None` for a kind there is not.
fn most(kind: u8) -> Option<usize> {
    match kind {
        DESCRIPTION => Some(16 * 1024 * 1024),
        UNIT => Some(80 * 1024 * 1024),
        FAILURE => Some(64 * 1024),
        _ => None,
    }
}

#[derive(ToValue, FromValue)]
#[map(crate = ::cibucan_media::guatiao)]
struct UnitBody {
    at: i64,
    length: u64,
    order: i64,
    flags: u32,
    part: Bytes,
}

#[derive(ToValue, FromValue)]
#[map(crate = ::cibucan_media::guatiao)]
struct FailureBody {
    status: u32,
    why: String,
}

/// What a frame holds.
#[expect(
    clippy::large_enum_variant,
    reason = "one is read at a time, and most are units"
)]
pub(super) enum Frame {
    Said(Map),
    Unit(Unit),
    Failure(ProviderError),
}

/// Writes one frame and flushes it, so the host has it now. Answers its bytes.
///
/// # Errors
///
/// The host is gone, or the body is larger than its kind's most, which is [`io::ErrorKind::InvalidData`]: nothing of
/// the frame is written then.
pub(super) fn write(to: &mut impl Write, kind: u8, body: &[u8]) -> io::Result<u64> {
    let length = u32::try_from(body.len())
        .ok()
        .filter(|_| most(kind).is_some_and(|most| body.len() <= most))
        .ok_or(io::ErrorKind::InvalidData)?;
    to.write_all(&[kind])?;
    to.write_all(&length.to_le_bytes())?;
    to.write_all(body)?;
    to.flush()?;
    Ok((HEADER + body.len()) as u64)
}

/// The body of a description's frame.
pub(super) fn description_body(description: &Map) -> Result<Vec<u8>, ProviderError> {
    wire::to_bytes_of(description)
        .map_err(|_| cibucan::error::internal("a description could not be written"))
}

/// The body of a unit's frame: its place, its order, its flags and its part 0. The mark of a changed description is
/// left out: the description's own frame says the change, to whoever takes the units.
pub(super) fn unit_body(unit: &Unit) -> Result<Vec<u8>, ProviderError> {
    let body = UnitBody {
        at: unit.start(),
        length: unit.length(),
        order: unit.order(),
        flags: unit.flags() & (flags::BEGINS | flags::GAP | flags::LAST),
        part: Bytes::from(unit.bytes(0).unwrap_or(&[]).to_vec()),
    };
    wire::to_bytes_of(&body).map_err(|_| cibucan::error::internal("a unit could not be written"))
}

/// The body of a failure's frame: its status and its words, cut to fit.
pub(super) fn failure_body(error: &ProviderError) -> Vec<u8> {
    let mut why = error.message().to_string();
    let mut end = why.len().min(16 * 1024);
    while !why.is_char_boundary(end) {
        end -= 1;
    }
    why.truncate(end);
    let body = FailureBody {
        status: u32::from(error.status),
        why,
    };
    wire::to_bytes_of(&body).unwrap_or_default()
}

/// The next frame of `from` and its bytes, `None` where it ends between two frames.
///
/// # Errors
///
/// Why what came is no frame, in words.
pub(super) fn read(from: &mut impl Read) -> Result<Option<(Frame, u64)>, String> {
    let cut = |_| "the worker's answer was cut short".to_string();
    let mut header = [0u8; HEADER];
    loop {
        match from.read(&mut header[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(why) if why.kind() == io::ErrorKind::Interrupted => {}
            Err(why) => return Err(cut(why)),
        }
    }
    from.read_exact(&mut header[1..]).map_err(cut)?;
    let [kind, a, b, c, d] = header;
    let most = most(kind).ok_or_else(|| format!("the worker sent a frame of no kind ({kind})"))?;
    let length = u32::from_le_bytes([a, b, c, d]) as usize;
    if length > most {
        return Err(format!(
            "the worker claims a frame of {length} bytes, more than the {most} its kind may be"
        ));
    }
    // Grown as the bytes come: a length with nothing behind it holds nothing.
    let mut body = Vec::new();
    Read::take(&mut *from, length as u64)
        .read_to_end(&mut body)
        .map_err(cut)?;
    if body.len() < length {
        return Err("the worker's answer was cut short".to_string());
    }
    let frame = frame_of(kind, &body)
        .map_err(|why| format!("the worker sent a frame that could not be read: {why}"))?;
    Ok(Some((frame, (HEADER + length) as u64)))
}

fn frame_of(kind: u8, body: &[u8]) -> Result<Frame, wire::WireError> {
    Ok(match kind {
        DESCRIPTION => Frame::Said(wire::decode_as::<CueDescription>(body)?.to_map()),
        UNIT => {
            let body = wire::decode_as::<UnitBody>(body)?;
            let mut unit = unit_of_vec(body.part.as_ref().to_vec());
            unit.set_place(body.at, body.length);
            unit.set_order(body.order);
            let said = body.flags & (flags::BEGINS | flags::GAP | flags::LAST);
            unit.set_flags(unit.flags() | said);
            Frame::Unit(unit)
        }
        _ => {
            let body = wire::decode_as::<FailureBody>(body)?;
            let status = Status::from(body.status);
            Frame::Failure(if status == Status::GUATIAO_OK {
                cibucan::error::internal(&body.why)
            } else {
                ProviderError::new(status, &body.why)
            })
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn framed(kind: u8, body: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        write(&mut bytes, kind, body).expect("written");
        bytes
    }

    fn why(bytes: &[u8]) -> String {
        match read(&mut &bytes[..]) {
            Err(why) => why,
            Ok(_) => panic!("read"),
        }
    }

    #[test]
    fn a_unit_crosses_as_it_was() {
        let mut unit = unit_of_vec(alloc::vec![7, 0, 9]);
        unit.set_place(1000, 40);
        unit.set_order(990);
        unit.set_flags(unit.flags() | flags::BEGINS | flags::GAP | flags::CHANGED);
        let bytes = framed(UNIT, &unit_body(&unit).expect("a body"));
        let Ok(Some((Frame::Unit(read), count))) = read(&mut &bytes[..]) else {
            panic!("a unit");
        };
        assert_eq!(count, bytes.len() as u64);
        assert_eq!(
            (read.start(), read.length(), read.order(), read.bytes(0)),
            (1000, 40, 990, Some(&[7, 0, 9][..]))
        );
        assert_eq!(read.flags(), unit.flags() & !flags::CHANGED);
    }

    #[test]
    fn a_failure_keeps_its_status_and_words() {
        let said = cibucan::error::unsupported("not that");
        let bytes = framed(FAILURE, &failure_body(&said));
        let Ok(Some((Frame::Failure(read), _))) = read(&mut &bytes[..]) else {
            panic!("a failure");
        };
        assert_eq!((read.status, read.message()), (said.status, "not that"));
    }

    #[test]
    fn what_is_no_frame_is_said() {
        assert!(matches!(read(&mut &[][..]), Ok(None)));
        let whole = framed(FAILURE, &failure_body(&cibucan::error::gone("x")));
        assert!(why(&whole[..3]).contains("cut short"));
        assert!(why(&whole[..whole.len() - 1]).contains("cut short"));
        assert!(why(&[9, 0, 0, 0, 0]).contains("no kind"));
        assert!(why(&[UNIT, 0xff, 0xff, 0xff, 0xff]).contains("claims a frame"));
        assert!(why(&[UNIT, 3, 0, 0, 0, 1, 2, 3]).contains("could not be read"));
        assert!(write(&mut Vec::new(), FAILURE, &alloc::vec![0; 70_000]).is_err());
    }
}
