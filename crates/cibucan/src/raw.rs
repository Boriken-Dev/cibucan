//! The one module that holds `unsafe`: a unit's layout, the table that gives it back, and the view of a batch of
//! units as the bytes a slot carries.
//!
//! Every type that crosses is `repr(C)`, holds only integers and raw pointers, and so is valid for any bit pattern:
//! viewing a slice of units as bytes, and bytes a peer wrote as units, never makes an invalid value. What can go
//! wrong is following a pointer: an owner's table, or a part's memory. Those are followed only for a unit made here
//! (by a constructor that took the memory or the table from safe code that owns it) or one that crossed a slot of
//! the `cibucan_run` kind, whose producer promises what the kind's documentation says.

use core::ffi::c_void;
use core::marker::PhantomData;
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering};

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// The most parts a unit has: four planes, the most any planar layout in common use carries (three of colour and one
/// of transparency). A layout with more planes splits across units, or keeps several in one part.
pub const MAX_PARTS: usize = 4;

/// One run of bytes of a unit: a plane, a block of samples, a range of a file, a device's surface.
///
/// For memory, `ptr` is the first byte, `len` the bytes in use, `capacity` the bytes that may be written and
/// `stride` the bytes from one row to the next (0 when it has no rows). For a range of a file, `ptr` is the
/// system's handle for the open file and `offset` where the range begins. For a surface, `ptr` is the device's own
/// object and `offset` its index among the device's surfaces where it has one.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part {
    /// The memory, the file's handle, or the surface's object.
    pub ptr: *mut u8,
    /// Where a file range begins; a surface's index. 0 for memory.
    pub offset: u64,
    /// The bytes in use.
    pub len: u64,
    /// The bytes that may be written.
    pub capacity: u64,
    /// The bytes from one row to the next; 0 when there are no rows.
    pub stride: u64,
}

impl Part {
    /// No part.
    pub const EMPTY: Part = Part {
        ptr: ptr::null_mut(),
        offset: 0,
        len: 0,
        capacity: 0,
        stride: 0,
    };
}

/// What holds a unit's buffers, and how it gives them back. `release` is called exactly once for every unit, from
/// whichever thread holds it last; `ready` answers whether a surface may be read now, and never sleeps.
#[repr(C)]
#[derive(Debug)]
pub struct OwnerTable {
    /// `size_of::<OwnerTable>()` as the owner was built: a later field is read only when it is inside.
    pub size: u32,
    /// Zero.
    pub reserved: u32,
    /// Gives the unit's buffers back. Required.
    pub release: unsafe extern "C" fn(ctx: *mut c_void, unit: *mut RawUnit),
    /// 1: ready; 0: not yet; negative: it never will be (the device failed). Null: always ready.
    pub ready: Option<unsafe extern "C" fn(ctx: *mut c_void, unit: *const RawUnit) -> i32>,
}

/// One unit as it crosses: fixed size, no name, no map, no text. Valid for any bit pattern; a slot whose `owner` is
/// null is empty.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RawUnit {
    /// Up to [`MAX_PARTS`]; `part_count` of them are used.
    pub parts: [Part; MAX_PARTS],
    /// Where it begins on the flow's axis, in the axis's unit.
    pub start: i64,
    /// How long it is on the axis; 0 when the flow has no axis.
    pub length: u64,
    /// [`flags`](crate::unit::flags).
    pub flags: u32,
    /// How many of `parts` are used.
    pub part_count: u8,
    /// What its parts are: [`buffer`](crate::unit::buffer).
    pub buffer: u8,
    /// Zero.
    pub reserved: u16,
    /// Which surface kind, by its place in the flow's description (1 the first); 0 for memory and files.
    pub surface: u32,
    /// Which fence kind `fence` is, by its place in the flow's description (1 the first); 0: none.
    pub fence_kind: u32,
    /// A fence the device signals when the surface is written, of `fence_kind`.
    pub fence: u64,
    /// Who gives it back: null for an empty slot.
    pub owner: *const OwnerTable,
    /// The owner's own pointer, handed to its table.
    pub ctx: *mut c_void,
    /// The owner's own number: which of its buffers this is.
    pub token: u64,
}

const _: () = assert!(size_of::<Part>() == 40);
const _: () = assert!(size_of::<RawUnit>() == 224);
const _: () = assert!(core::mem::offset_of!(RawUnit, start) == 160);
const _: () = assert!(core::mem::offset_of!(RawUnit, flags) == 176);
const _: () = assert!(core::mem::offset_of!(RawUnit, owner) == 200);
const _: () = assert!(align_of::<RawUnit>() == 8);

impl RawUnit {
    /// An empty slot.
    pub const EMPTY: RawUnit = RawUnit {
        parts: [Part::EMPTY; MAX_PARTS],
        start: 0,
        length: 0,
        flags: 0,
        part_count: 0,
        buffer: 0,
        reserved: 0,
        surface: 0,
        fence_kind: 0,
        fence: 0,
        owner: ptr::null(),
        ctx: ptr::null_mut(),
        token: 0,
    };

    /// Whether the slot holds a unit.
    pub fn is_filled(&self) -> bool {
        !self.owner.is_null()
    }
}

// SAFETY: a unit's pointers are handed with it: an owner's table is `Sync` by its contract (it may be called from
// any thread), and the memory a unit names belongs to whoever holds the unit.
unsafe impl Send for RawUnit {}
// SAFETY: as above; through `&RawUnit` nothing is written.
unsafe impl Sync for RawUnit {}

/// What a Rust owner does: gives back a unit's buffers, and says whether a surface is ready.
pub trait Owner: Send + Sync + 'static {
    /// Gives back the buffers of `unit`, which is the owner's own (its `token` and parts are what it made).
    fn release(&self, unit: &RawUnit);

    /// Whether `unit`'s surface may be read now: 1 ready, 0 not yet, negative never. Never sleeps.
    fn ready(&self, unit: &RawUnit) -> i32 {
        let _ = unit;
        1
    }
}

struct Tables<O>(PhantomData<O>);

impl<O: Owner> Tables<O> {
    const TABLE: OwnerTable = OwnerTable {
        size: size_of::<OwnerTable>() as u32,
        reserved: 0,
        release: release_shim::<O>,
        ready: Some(ready_shim::<O>),
    };
}

/// # Safety
///
/// `ctx` is an `Arc<O>` turned into a pointer by [`Unit::owned_by`], counted once for this unit; `unit` is valid.
unsafe extern "C" fn release_shim<O: Owner>(ctx: *mut c_void, unit: *mut RawUnit) {
    // SAFETY: by this function's contract the count taken for this unit is given back here, once.
    let owner = unsafe { Arc::from_raw(ctx.cast_const().cast::<O>()) };
    // SAFETY: `unit` is valid for reading by this function's contract.
    let raw = unsafe { &*unit };
    // A panic must not unwind into a caller of another language.
    let _ = std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| owner.release(raw)));
}

/// # Safety
///
/// As [`release_shim`], without giving the count back.
unsafe extern "C" fn ready_shim<O: Owner>(ctx: *mut c_void, unit: *const RawUnit) -> i32 {
    // SAFETY: the unit holds a count on the owner until it is released, so the pointer is live.
    let owner = unsafe { &*ctx.cast_const().cast::<O>() };
    // SAFETY: `unit` is valid for reading by this function's contract.
    let raw = unsafe { &*unit };
    std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| owner.ready(raw))).unwrap_or(-1)
}

/// One unit, held: move-only, given back exactly once when dropped, from whichever thread drops it.
pub struct Unit {
    raw: RawUnit,
}

impl core::fmt::Debug for Unit {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Unit")
            .field("start", &self.raw.start)
            .field("length", &self.raw.length)
            .field("flags", &self.raw.flags)
            .field("parts", &self.raw.part_count)
            .field("buffer", &self.raw.buffer)
            .finish_non_exhaustive()
    }
}

impl Unit {
    /// A unit of `raw`'s parts and place, given back to `owner` when dropped. `raw.owner` and `raw.ctx` are set
    /// here; whatever they held is ignored.
    ///
    /// # Safety
    ///
    /// Each used part of `raw` is what [`buffer`](crate::unit::buffer) says it is, and for memory, `ptr` is valid
    /// for reading `len` and writing `capacity` bytes (writing only when [`flags::WRITABLE`](crate::unit::flags)
    /// is set) until `owner` is asked to release it, with nothing else writing it meanwhile.
    pub unsafe fn owned_by<O: Owner>(owner: &Arc<O>, mut raw: RawUnit) -> Unit {
        raw.owner = &Tables::<O>::TABLE;
        raw.ctx = Arc::into_raw(Arc::clone(owner)).cast_mut().cast::<c_void>();
        raw.part_count = raw.part_count.min(MAX_PARTS as u8);
        Unit { raw }
    }

    /// The unit a filled slot holds.
    ///
    /// # Safety
    ///
    /// `raw.owner` is a live [`OwnerTable`] whose `release` gives `raw` back, and `raw`'s parts are as
    /// [`owned_by`](Unit::owned_by) requires; nothing else will release it.
    pub unsafe fn from_raw(raw: RawUnit) -> Option<Unit> {
        // Not `then_some`: its argument is made first, and an empty record made a `Unit` would be released on drop.
        if raw.is_filled() {
            Some(Unit { raw })
        } else {
            None
        }
    }

    /// The unit as it crosses, no longer given back by this value: whoever holds the record releases it.
    pub fn into_raw(self) -> RawUnit {
        let raw = self.raw;
        core::mem::forget(self);
        raw
    }

    /// The record.
    pub fn raw(&self) -> &RawUnit {
        &self.raw
    }

    /// Where it begins on the axis.
    pub fn start(&self) -> i64 {
        self.raw.start
    }

    /// How long it is on the axis.
    pub fn length(&self) -> u64 {
        self.raw.length
    }

    /// Its flags.
    pub fn flags(&self) -> u32 {
        self.raw.flags
    }

    /// Sets its place on the axis.
    pub fn set_place(&mut self, start: i64, length: u64) {
        self.raw.start = start;
        self.raw.length = length;
    }

    /// Sets the flags, keeping [`WRITABLE`](crate::unit::flags::WRITABLE) and
    /// [`LENT`](crate::unit::flags::LENT) as they were.
    pub fn set_flags(&mut self, flags: u32) {
        let kept = self.raw.flags & (crate::unit::flags::WRITABLE | crate::unit::flags::LENT);
        let given = flags & !(crate::unit::flags::WRITABLE | crate::unit::flags::LENT);
        self.raw.flags = kept | given;
    }

    /// Marks a lent unit filled: it is the lender's again, with what was written.
    pub fn mark_filled(&mut self) {
        self.raw.flags &= !crate::unit::flags::LENT;
    }

    /// The used parts.
    pub fn parts(&self) -> &[Part] {
        &self.raw.parts[..usize::from(self.raw.part_count)]
    }

    /// What its parts are.
    pub fn buffer(&self) -> u8 {
        self.raw.buffer
    }

    /// The bytes in use of memory part `at`; `None` for another kind of buffer or a part it does not have.
    pub fn bytes(&self, at: usize) -> Option<&[u8]> {
        let part = self.memory(at)?;
        if part.len == 0 {
            return Some(&[]);
        }
        let len = usize::try_from(part.len).ok()?;
        // SAFETY: a memory part is valid for reading `len` bytes while the unit is held (`owned_by`'s contract).
        Some(unsafe { core::slice::from_raw_parts(part.ptr.cast_const(), len) })
    }

    /// Memory part `at` to be written, its whole capacity; `None` unless the unit is writable memory.
    pub fn bytes_mut(&mut self, at: usize) -> Option<&mut [u8]> {
        if self.raw.flags & crate::unit::flags::WRITABLE == 0 {
            return None;
        }
        let part = *self.memory(at)?;
        if part.capacity == 0 {
            return Some(&mut []);
        }
        let capacity = usize::try_from(part.capacity).ok()?;
        // SAFETY: a writable memory part is valid for writing `capacity` bytes while the unit is held, and nothing
        // else writes it (`owned_by`'s contract); `&mut self` makes this the only view.
        Some(unsafe { core::slice::from_raw_parts_mut(part.ptr, capacity) })
    }

    /// Sets how many bytes of part `at` are in use, at most its capacity. Answers whether it could.
    pub fn set_len(&mut self, at: usize, len: u64) -> bool {
        match self.raw.parts.get_mut(at) {
            Some(part) if at < usize::from(self.raw.part_count) && len <= part.capacity => {
                part.len = len;
                true
            }
            _ => false,
        }
    }

    /// Sets the row stride of part `at`.
    pub fn set_stride(&mut self, at: usize, stride: u64) {
        if at < usize::from(self.raw.part_count) {
            self.raw.parts[at].stride = stride;
        }
    }

    fn memory(&self, at: usize) -> Option<&Part> {
        if self.raw.buffer != crate::unit::buffer::MEMORY || at >= usize::from(self.raw.part_count)
        {
            return None;
        }
        let part = &self.raw.parts[at];
        (!part.ptr.is_null() || part.capacity == 0).then_some(part)
    }

    /// Whether its surface may be read now: 1 ready, 0 not yet, negative never. Memory and files are always ready.
    /// Never sleeps.
    pub fn ready(&self) -> i32 {
        // SAFETY: a held unit's owner table is live until it is released.
        let table = unsafe { &*self.raw.owner };
        if (table.size as usize) < core::mem::offset_of!(OwnerTable, ready) + size_of::<usize>() {
            return 1;
        }
        match table.ready {
            // SAFETY: the table's contract: `ready` may be called on a held unit from any thread.
            Some(ready) => unsafe { ready(self.raw.ctx, &self.raw) },
            None => 1,
        }
    }
}

impl Drop for Unit {
    fn drop(&mut self) {
        let owner = self.raw.owner;
        // SAFETY: a held unit's owner is live, and dropping is the one time it is given back.
        unsafe { ((*owner).release)(self.raw.ctx, &mut self.raw) };
    }
}

/// A pool of memory: `count` buffers of `size` bytes each, made once. Taking one makes no allocation; dropping its
/// unit puts it back, from any thread.
pub struct Pool {
    shared: Arc<PoolShared>,
}

struct PoolShared {
    /// The buffers, one block each, from `Box::into_raw`: held as raw pointers so that no `Box` is ever moved or
    /// borrowed while a unit writes through its pointer. Freed when the pool's last handle goes.
    blocks: Vec<*mut [u8]>,
    size: usize,
    free: std::sync::Mutex<Vec<u32>>,
    out: AtomicUsize,
    returned: Option<Arc<dyn Fn() + Send + Sync>>,
}

// SAFETY: the raw pointers are into `blocks`, which the pool owns and never moves; a buffer is written only by the
// one unit that holds it.
unsafe impl Send for PoolShared {}
// SAFETY: as above; the free list is behind a lock.
unsafe impl Sync for PoolShared {}

impl Drop for PoolShared {
    fn drop(&mut self) {
        for block in self.blocks.drain(..) {
            // SAFETY: each block came from `Box::into_raw` and is freed once, here; no unit is out, since each holds
            // a handle on this owner.
            drop(unsafe { Box::from_raw(block) });
        }
    }
}

impl core::fmt::Debug for Pool {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Pool")
            .field("count", &self.shared.blocks.len())
            .field("out", &self.out())
            .finish()
    }
}

impl Owner for PoolShared {
    fn release(&self, unit: &RawUnit) {
        let mut free = self
            .free
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Within its capacity: a pool's free list never grows past its count.
        if free.len() < free.capacity() {
            free.push(unit.token as u32);
        }
        drop(free);
        self.out.fetch_sub(1, Ordering::AcqRel);
        if let Some(returned) = &self.returned {
            returned();
        }
    }
}

impl Pool {
    /// `count` buffers of `size` bytes each.
    pub fn new(count: usize, size: usize) -> Pool {
        Pool::build(count, size, None)
    }

    /// The same, calling `returned` each time a buffer comes back: how a source that waits for room is woken.
    pub fn with_return(count: usize, size: usize, returned: Arc<dyn Fn() + Send + Sync>) -> Pool {
        Pool::build(count, size, Some(returned))
    }

    fn build(count: usize, size: usize, returned: Option<Arc<dyn Fn() + Send + Sync>>) -> Pool {
        let count = count.min(u32::MAX as usize);
        let blocks: Vec<*mut [u8]> = (0..count)
            .map(|_| Box::into_raw(alloc::vec![0u8; size].into_boxed_slice()))
            .collect();
        let free = (0..count as u32).rev().collect();
        Pool {
            shared: Arc::new(PoolShared {
                blocks,
                size,
                free: std::sync::Mutex::new(free),
                out: AtomicUsize::new(0),
                returned,
            }),
        }
    }

    /// A buffer as a writable unit of one part, nothing in use; `None` when every buffer is out.
    pub fn take(&self) -> Option<Unit> {
        let at = self
            .shared
            .free
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop()?;
        self.shared.out.fetch_add(1, Ordering::AcqRel);
        let mut raw = RawUnit::EMPTY;
        raw.parts[0] = Part {
            ptr: self.shared.blocks[at as usize].cast::<u8>(),
            offset: 0,
            len: 0,
            capacity: self.shared.size as u64,
            stride: 0,
        };
        raw.part_count = 1;
        raw.buffer = crate::unit::buffer::MEMORY;
        raw.flags = crate::unit::flags::WRITABLE;
        raw.token = u64::from(at);
        // SAFETY: the block is the pool's, never moved, and out of the free list until this unit gives it back.
        Some(unsafe { Unit::owned_by(&self.shared, raw) })
    }

    /// Another handle on the same buffers.
    pub fn share(&self) -> Pool {
        Pool {
            shared: Arc::clone(&self.shared),
        }
    }

    /// How many buffers are out.
    pub fn out(&self) -> usize {
        self.shared.out.load(Ordering::Acquire)
    }

    /// How many buffers it has.
    pub fn count(&self) -> usize {
        self.shared.blocks.len()
    }

    /// The size of each buffer.
    pub fn size(&self) -> usize {
        self.shared.size
    }
}

/// A unit over memory of its own, made once: for setup, a test, or memory a caller lends. Writable.
pub fn unit_of_vec(bytes: Vec<u8>) -> Unit {
    /// The block, from `Box::into_raw`, until it is given back.
    struct Held(std::sync::Mutex<Option<Block>>);
    struct Block(*mut [u8]);
    // SAFETY: the block is reached only through the unit's pointer and, once given back, by `release` alone.
    unsafe impl Send for Block {}
    impl Owner for Held {
        fn release(&self, _: &RawUnit) {
            let block = self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(Block(block)) = block {
                // SAFETY: from `Box::into_raw` below, taken out once; the unit that wrote through it is gone.
                drop(unsafe { Box::from_raw(block) });
            }
        }
    }
    let len = bytes.len() as u64;
    let block = Box::into_raw(bytes.into_boxed_slice());
    let mut raw = RawUnit::EMPTY;
    raw.parts[0] = Part {
        ptr: block.cast::<u8>(),
        offset: 0,
        len,
        capacity: len,
        stride: 0,
    };
    raw.part_count = 1;
    raw.buffer = crate::unit::buffer::MEMORY;
    raw.flags = crate::unit::flags::WRITABLE;
    let owner = Arc::new(Held(std::sync::Mutex::new(Some(Block(block)))));
    // SAFETY: the block is the owner's, which no one else reaches, and is freed only by `release`.
    unsafe { Unit::owned_by(&owner, raw) }
}

/// A unit that names something this crate never reads: a device's surface or a range of a file, by `parts`. Its
/// owner says when a surface is ready and gives it back.
pub fn unit_of_handle<O: Owner>(
    owner: &Arc<O>,
    buffer: u8,
    parts: &[Part],
    surface: u32,
    token: u64,
) -> Unit {
    let mut raw = RawUnit::EMPTY;
    let buffer = if buffer == crate::unit::buffer::MEMORY {
        crate::unit::buffer::SURFACE
    } else {
        buffer
    };
    for (slot, part) in raw.parts.iter_mut().zip(parts) {
        *slot = *part;
    }
    raw.part_count = parts.len().min(MAX_PARTS) as u8;
    raw.buffer = buffer;
    raw.surface = surface;
    raw.token = token;
    // SAFETY: nothing here reads a part that is not memory, and this unit is never memory.
    unsafe { Unit::owned_by(owner, raw) }
}

/// Units a caller owns, in slots made once: what it offers a run, or the room a run fills. Dropping it gives back
/// every unit still in it.
pub struct Slots {
    slots: Vec<RawUnit>,
}

impl core::fmt::Debug for Slots {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Slots")
            .field("capacity", &self.slots.len())
            .field("filled", &self.filled())
            .finish()
    }
}

impl Slots {
    /// `capacity` empty slots.
    pub fn new(capacity: usize) -> Slots {
        Slots {
            slots: alloc::vec![RawUnit::EMPTY; capacity.max(1)],
        }
    }

    /// How many slots there are.
    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// How many hold a unit.
    pub fn filled(&self) -> usize {
        self.slots.iter().filter(|slot| slot.is_filled()).count()
    }

    /// Whether none holds a unit.
    pub fn is_empty(&self) -> bool {
        !self.slots.iter().any(RawUnit::is_filled)
    }

    /// Whether every slot holds one.
    pub fn is_full(&self) -> bool {
        self.slots.iter().all(RawUnit::is_filled)
    }

    /// Puts `unit` in the first empty slot, or hands it back when there is none.
    ///
    /// # Errors
    ///
    /// The unit, when every slot holds one.
    pub fn put(&mut self, unit: Unit) -> Result<(), Unit> {
        match self.slots.iter_mut().find(|slot| !slot.is_filled()) {
            Some(slot) => {
                *slot = unit.into_raw();
                Ok(())
            }
            None => Err(unit),
        }
    }

    /// Takes the first unit, in slot order.
    pub fn take(&mut self) -> Option<Unit> {
        let slot = self.slots.iter_mut().find(|slot| slot.is_filled())?;
        let raw = core::mem::replace(slot, RawUnit::EMPTY);
        // SAFETY: a filled slot of `Slots` holds a unit put there by `put` or by a run's slot, given to it whole.
        unsafe { Unit::from_raw(raw) }
    }

    /// Moves the units to the front, keeping their order.
    pub fn compact(&mut self) {
        let mut to = 0;
        for from in 0..self.slots.len() {
            if self.slots[from].is_filled() {
                self.slots.swap(to, from);
                to += 1;
            }
        }
    }

    /// The slots as the bytes a slot of the `cibucan_run` kind carries.
    pub fn as_bytes_mut(&mut self) -> &mut [u8] {
        let len = self.slots.len() * size_of::<RawUnit>();
        // SAFETY: `RawUnit` is `repr(C)` of integers and raw pointers with no padding a read could observe as
        // uninitialised (every slot was written whole), and is valid for any bit pattern; the view borrows the
        // slots mutably for its life.
        unsafe { core::slice::from_raw_parts_mut(self.slots.as_mut_ptr().cast::<u8>(), len) }
    }
}

impl Drop for Slots {
    fn drop(&mut self) {
        while let Some(unit) = self.take() {
            drop(unit);
        }
    }
}

/// The units a slot of the `cibucan_run` kind carries, viewed in place: what a run takes from, or fills.
pub struct Batch<'a> {
    slots: &'a mut [RawUnit],
}

impl core::fmt::Debug for Batch<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Batch")
            .field("capacity", &self.slots.len())
            .finish()
    }
}

/// Why bytes are not a batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotABatch;

impl core::fmt::Display for NotABatch {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("not a whole number of aligned units")
    }
}

impl core::error::Error for NotABatch {}

impl<'a> Batch<'a> {
    /// The units in `bytes`.
    ///
    /// # Safety
    ///
    /// Every filled slot holds a unit as [`Unit::from_raw`] requires, which the caller hands over to whoever takes
    /// it from the batch: bytes that crossed a slot of the `cibucan_run` kind, whose producer promised it.
    ///
    /// # Errors
    ///
    /// [`NotABatch`] when `bytes` is not a whole number of units, or not aligned for one.
    pub unsafe fn from_bytes(bytes: &'a mut [u8]) -> Result<Batch<'a>, NotABatch> {
        if !bytes.len().is_multiple_of(size_of::<RawUnit>())
            || bytes.as_ptr().align_offset(align_of::<RawUnit>()) != 0
        {
            return Err(NotABatch);
        }
        let count = bytes.len() / size_of::<RawUnit>();
        // SAFETY: aligned, whole units, valid for any bit pattern; the view borrows `bytes` mutably for its life.
        let slots =
            unsafe { core::slice::from_raw_parts_mut(bytes.as_mut_ptr().cast::<RawUnit>(), count) };
        Ok(Batch { slots })
    }

    /// A batch over the caller's own slots.
    pub fn of(slots: &'a mut Slots) -> Batch<'a> {
        Batch {
            slots: &mut slots.slots,
        }
    }

    /// How many slots.
    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// Whether slot `at` holds a unit.
    pub fn is_filled(&self, at: usize) -> bool {
        self.slots.get(at).is_some_and(RawUnit::is_filled)
    }

    /// Takes the unit in slot `at`, leaving it empty.
    pub fn take(&mut self, at: usize) -> Option<Unit> {
        let slot = self.slots.get_mut(at)?;
        let raw = core::mem::replace(slot, RawUnit::EMPTY);
        // SAFETY: a filled slot holds a unit as `from_bytes` (or `of`) promised, handed to the taker whole.
        unsafe { Unit::from_raw(raw) }
    }

    /// Puts `unit` in slot `at` when it is empty.
    ///
    /// # Errors
    ///
    /// The unit, when the slot is filled or not there.
    pub fn put_at(&mut self, at: usize, unit: Unit) -> Result<(), Unit> {
        match self.slots.get_mut(at) {
            Some(slot) if !slot.is_filled() => {
                *slot = unit.into_raw();
                Ok(())
            }
            _ => Err(unit),
        }
    }

    /// Puts `unit` in the first empty slot.
    ///
    /// # Errors
    ///
    /// The unit, when every slot holds one.
    pub fn put(&mut self, unit: Unit) -> Result<(), Unit> {
        match self.slots.iter().position(|slot| !slot.is_filled()) {
            Some(at) => self.put_at(at, unit),
            None => Err(unit),
        }
    }

    /// The lent unit in slot `at` (flag `LENT`): memory its lender wants filled, taken out to be written and put back
    /// with [`put_at`](Batch::put_at).
    pub fn take_lent(&mut self, at: usize) -> Option<Unit> {
        let lent = self
            .slots
            .get(at)
            .is_some_and(|slot| slot.is_filled() && slot.flags & crate::unit::flags::LENT != 0);
        if lent { self.take(at) } else { None }
    }
}

/// The units of a slot of the `cibucan_run` kind, as a run implemented through [`Flow`](crate::flow::Flow) receives
/// them.
pub(crate) fn batch_of_slot(units: &mut [u8]) -> Result<Batch<'_>, NotABatch> {
    // SAFETY: these bytes crossed a slot of the `cibucan_run` kind, whose caller promises every filled slot is a
    // unit it hands over (the kind's contract); `from_bytes` checks their size and alignment.
    unsafe { Batch::from_bytes(units) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unit::flags;

    #[test]
    fn a_pooled_unit_goes_back_once_when_dropped() {
        let pool = Pool::new(2, 16);
        let mut a = pool.take().expect("a buffer");
        a.bytes_mut(0).expect("writable")[..3].copy_from_slice(b"abc");
        assert!(a.set_len(0, 3));
        assert_eq!(a.bytes(0), Some(&b"abc"[..]));
        let b = pool.take().expect("a second");
        assert!(pool.take().is_none());
        assert_eq!(pool.out(), 2);
        drop(a);
        assert_eq!(pool.out(), 1);
        let c = pool.take().expect("back in the pool");
        drop((b, c));
        assert_eq!(pool.out(), 0);
    }

    #[test]
    fn a_unit_crosses_as_bytes_and_comes_back_whole() {
        let pool = Pool::new(4, 8);
        let mut slots = Slots::new(4);
        for at in 0..3 {
            let mut unit = pool.take().expect("a buffer");
            unit.set_place(at, 1);
            slots.put(unit).expect("room");
        }
        let bytes = slots.as_bytes_mut();
        // SAFETY: the bytes are the slots just filled with pool units.
        let mut batch = unsafe { Batch::from_bytes(bytes) }.expect("a batch");
        let taken = batch.take(1).expect("the second");
        assert_eq!(taken.start(), 1);
        assert!(!batch.is_filled(1));
        drop(taken);
        assert_eq!(pool.out(), 2);
        drop(slots);
        assert_eq!(pool.out(), 0);
    }

    #[test]
    fn bytes_that_are_not_whole_units_are_refused() {
        let mut bytes = alloc::vec![0u8; size_of::<RawUnit>() + 1];
        // SAFETY: every slot is empty (zeroes), so nothing is followed.
        assert!(unsafe { Batch::from_bytes(&mut bytes) }.is_err());
    }

    #[test]
    fn a_lent_unit_is_filled_in_place_and_stays_its_lenders() {
        let pool = Pool::new(1, 8);
        let mut lent = pool.take().expect("a buffer");
        lent.set_flags(flags::LENT);
        // set_flags keeps LENT as it was: it is set through the raw record by a lender.
        assert_eq!(lent.flags() & flags::LENT, 0);
        let mut raw = lent.into_raw();
        raw.flags |= flags::LENT;
        let mut slots = Slots::new(1);
        // SAFETY: the record is the pool's unit just let go.
        slots
            .put(unsafe { Unit::from_raw(raw) }.expect("filled"))
            .expect("room");
        let mut batch = Batch::of(&mut slots);
        let mut unit = batch.take_lent(0).expect("lent");
        unit.bytes_mut(0).expect("writable")[0] = 7;
        unit.set_len(0, 1);
        unit.mark_filled();
        batch.put_at(0, unit).expect("its slot");
        let back = slots.take().expect("filled");
        assert_eq!(back.bytes(0), Some(&[7u8][..]));
        assert_eq!(back.flags() & flags::LENT, 0);
    }

    #[test]
    fn a_surface_answers_its_owners_readiness() {
        struct Late(AtomicUsize);
        impl Owner for Late {
            fn release(&self, _: &RawUnit) {}
            fn ready(&self, _: &RawUnit) -> i32 {
                i32::from(self.0.fetch_add(1, Ordering::AcqRel) >= 2)
            }
        }
        let owner = Arc::new(Late(AtomicUsize::new(0)));
        let unit = unit_of_handle(&owner, crate::unit::buffer::SURFACE, &[Part::EMPTY], 1, 0);
        assert_eq!(unit.ready(), 0);
        assert_eq!(unit.ready(), 0);
        assert_eq!(unit.ready(), 1);
        assert!(unit.bytes(0).is_none());
        drop(unit);
        assert_eq!(Arc::strong_count(&owner), 1);
    }

    #[test]
    fn a_vec_unit_frees_its_memory_when_dropped() {
        let unit = unit_of_vec(b"hello".to_vec());
        assert_eq!(unit.bytes(0), Some(&b"hello"[..]));
        let raw = unit.into_raw();
        // SAFETY: the record was just let go by its unit.
        drop(unsafe { Unit::from_raw(raw) });
    }
}
