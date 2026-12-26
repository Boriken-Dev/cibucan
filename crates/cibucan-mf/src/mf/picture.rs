//! Decoded pictures as units, each held by what must stay until it is given back.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use cibucan::Unit;
use cibucan::unit::{Owner, Part, RawUnit, buffer};
use cibucan_media::forms::PictureDetail;

use super::gpu::{Landed, OnDevice};
use super::system::Event;

/// The bytes of a detail.
const DETAIL: usize = size_of::<PictureDetail>();

/// Where the picture sits in the coded one. Its first column and row are even, colour being at half of both.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Crop {
    /// Bytes to its first column, the same for light and for colour.
    pub skip: usize,
    /// Rows of light above it.
    pub above: usize,
    /// The bytes of a row of light.
    pub row: usize,
    /// The bytes of a pair of colour: a row of colour is whole pairs, of an odd width too.
    pub pair: usize,
    /// Rows of light.
    pub rows: usize,
}

/// A plane in the memory it was cut from: where it begins, the bytes of a row, and its rows.
struct Plane {
    begin: usize,
    row: usize,
    rows: usize,
}

impl Crop {
    /// The two planes of the picture, in memory with `coded` rows of light of `pitch` bytes and then its colour.
    /// `None` when it does not lie in them.
    fn planes(&self, pitch: usize, coded: usize) -> Option<[Plane; 2]> {
        let pairs = self.row.next_multiple_of(self.pair);
        let fits = self.rows > 0 && self.skip + pairs <= pitch && self.above + self.rows <= coded;
        fits.then(|| {
            [
                Plane {
                    begin: self.above * pitch + self.skip,
                    row: self.row,
                    rows: self.rows,
                },
                Plane {
                    begin: (coded + self.above / 2) * pitch + self.skip,
                    row: pairs,
                    rows: self.rows.div_ceil(2),
                },
            ]
        })
    }
}

/// The room there is for pictures left on the device: how many are held outside, and whom to wake when one is given
/// back.
#[derive(Debug)]
pub(crate) struct Room {
    out: AtomicU32,
    wake: Arc<Event>,
}

impl Room {
    pub(crate) fn new(wake: Arc<Event>) -> Room {
        Room {
            out: AtomicU32::new(0),
            wake,
        }
    }

    pub(crate) fn out(&self) -> u32 {
        self.out.load(Ordering::Acquire)
    }
}

/// What a unit holds, with its detail. Everything goes with the last unit on it: each holds a count on its owner,
/// so there is nothing more to do when one is given back.
struct Held<T> {
    detail: [u8; DETAIL],
    what: T,
}

impl<T: Send + Sync + 'static> Owner for Held<T> {
    fn release(&self, _unit: &RawUnit) {}

    fn share(&self, unit: &RawUnit) -> Option<RawUnit> {
        Some(*unit)
    }
}

impl<T> Held<T> {
    fn new(detail: &PictureDetail, what: T) -> Arc<Held<T>> {
        let mut bytes = [0; DETAIL];
        detail.write(&mut bytes);
        Arc::new(Held {
            detail: bytes,
            what,
        })
    }

    /// The record of a unit on this, its parts still to be named.
    fn record(&self, kind: u8) -> RawUnit {
        RawUnit {
            buffer: kind,
            detail: self.detail.as_ptr(),
            detail_len: DETAIL as u64,
            ..RawUnit::EMPTY
        }
    }
}

fn part(data: *mut u8, plane: &Plane, stride: usize) -> Part {
    let len = ((plane.rows - 1) * stride + plane.row) as u64;
    Part {
        ptr: data.wrapping_add(plane.begin),
        offset: 0,
        len,
        capacity: len,
        stride: stride as u64,
    }
}

/// The picture `crop` cuts out of `landed`; `None` when it is not all there.
pub(crate) fn in_memory(landed: Landed, crop: Crop, detail: &PictureDetail) -> Option<Unit> {
    let [light, colour] = crop.planes(landed.pitch, landed.rows)?;
    let (data, pitch) = (landed.data, landed.pitch);
    let owner = Held::new(detail, landed);
    let mut raw = owner.record(buffer::MEMORY);
    raw.parts[0] = part(data, &light, pitch);
    raw.parts[1] = part(data, &colour, pitch);
    raw.part_count = 2;
    // SAFETY: both planes lie in the mapped texture, `rows` and half as many again of `pitch` bytes, as `planes`
    // measured; it stays mapped, and is only read, until the owner goes with the last unit on it. The detail is the
    // owner's too.
    Some(unsafe { Unit::owned_by(&owner, raw) })
}

/// The picture `crop` cuts out of `bytes`, copied: `coded` rows of light of `pitch` bytes, then colour. `None` when
/// it is not all there.
pub(crate) fn copied(
    bytes: &[u8],
    pitch: usize,
    coded: usize,
    crop: Crop,
    detail: &PictureDetail,
) -> Option<Unit> {
    let planes = crop.planes(pitch, coded)?;
    let stride = planes[1].row;
    let mut own = Vec::with_capacity(stride * (planes[0].rows + planes[1].rows));
    for plane in &planes {
        for at in 0..plane.rows {
            let begin = plane.begin + at * pitch;
            own.extend_from_slice(bytes.get(begin..begin + plane.row)?);
            own.resize(own.len().next_multiple_of(stride), 0);
        }
    }
    let after = stride * planes[0].rows;
    let owner = Held::new(detail, own.into_boxed_slice());
    // Never written through: units on the same bytes are read-only.
    let data = owner.what.as_ptr().cast_mut();
    let mut raw = owner.record(buffer::MEMORY);
    for (at, plane) in planes.iter().enumerate() {
        let begin = at * after;
        raw.parts[at] = part(data, &Plane { begin, ..*plane }, stride);
    }
    raw.part_count = 2;
    // SAFETY: both planes are in the owner's own bytes, rows of `stride` bytes as pushed above, never written again
    // and freed with the owner. The detail is the owner's too.
    Some(unsafe { Unit::owned_by(&owner, raw) })
}

/// A picture that stays on the device, and the place it takes there.
struct Placed {
    /// Nothing once it is given back.
    picture: Option<OnDevice>,
    room: Arc<Room>,
}

impl Drop for Placed {
    fn drop(&mut self) {
        // Its texture is to be had again before anyone is told there is room.
        self.picture = None;
        self.room.out.fetch_sub(1, Ordering::AcqRel);
        self.room.wake.set();
    }
}

/// `picture` as a unit, counted in `room` until it is given back.
pub(crate) fn on_device(picture: OnDevice, room: &Arc<Room>, detail: &PictureDetail) -> Unit {
    room.out.fetch_add(1, Ordering::AcqRel);
    let texture = picture.raw();
    let owner = Held::new(
        detail,
        Placed {
            picture: Some(picture),
            room: Arc::clone(room),
        },
    );
    let mut raw = owner.record(buffer::SURFACE);
    raw.parts[0] = Part {
        ptr: texture,
        ..Part::EMPTY
    };
    raw.part_count = 1;
    // The first, and only, kind its description names.
    raw.surface = 1;
    // SAFETY: the one part is a surface, never followed as memory; the texture and the detail are the owner's.
    unsafe { Unit::owned_by(&owner, raw) }
}
