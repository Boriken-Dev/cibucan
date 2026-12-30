//! What the published bindings to FFmpeg's libraries have no word for,
//! said to the libraries directly.
//!
//! This file and the modules under it are the crate's `unsafe`, kept
//! to what the bindings leave out. Each function here is safe to call:
//! what it is given owns what it points at.

use ffmpeg_next as ffmpeg;

use ffmpeg::{codec, ffi, format};

pub(crate) mod subtitles;

/// What FFmpeg asks to be left zeroed after any description it is to
/// read (`AV_INPUT_BUFFER_PADDING_SIZE`), in bytes.
const PADDING: usize = 64;

/// Forgets what the container a stream came out of called its codec, so
/// that the one it goes into names it its own way. A transport stream
/// tags each stream with its stream type, which MP4 and Matroska take
/// for a name they do not know and refuse.
pub(crate) fn forget_tag(stream: &mut format::stream::StreamMut<'_>) {
    // SAFETY: the pointer is to the stream `stream` borrows from its
    // output, which outlives the borrow, and every stream is made with
    // its parameters allocated (`avformat_new_stream`).
    unsafe {
        let parameters = (*stream.as_mut_ptr()).codecpar;
        if !parameters.is_null() {
            (*parameters).codec_tag = 0;
        }
    }
}

/// Writes `description` into parameters as what describes their stream.
/// The parameters must be a copy of their own (`clone`), not a stream's.
pub(crate) fn describe(
    parameters: &mut codec::Parameters,
    description: &[u8],
) -> Result<(), String> {
    let size = i32::try_from(description.len()).map_err(|_| "a description too long")?;
    // SAFETY: the pointer is to what `parameters` holds, alive and ours
    // alone for the borrow. What is written is allocated by FFmpeg's
    // own allocator, which is what frees it with the parameters, with
    // the zeroed room after it that FFmpeg reads into; what was there
    // is freed first by the same allocator, which takes null.
    unsafe {
        let parameters = parameters.as_mut_ptr();
        let held = ffi::av_mallocz(description.len() + PADDING).cast::<u8>();
        if held.is_null() {
            return Err("no memory for a stream's description".to_string());
        }
        core::ptr::copy_nonoverlapping(description.as_ptr(), held, description.len());
        ffi::av_free((*parameters).extradata.cast());
        (*parameters).extradata = held;
        (*parameters).extradata_size = size;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// Input and output through a reader and a writer of this process: no pipe named by a number, so the libraries run
// in process on every system.

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ffi::{c_int, c_void};
use core::mem::ManuallyDrop;
use core::ops::{Deref, DerefMut};
use std::sync::LazyLock;

use cibucan::unit::{Owner, Part, RawUnit, Unit, buffer, flags};
use cibucan_media::forms::PictureDetail;
use ffmpeg::codec::packet::Mut as _;
use ffmpeg::{Dictionary, frame};

/// What the libraries read from.
pub(crate) type Reading = Box<dyn std::io::Read + Send>;
/// What the libraries write to.
pub(crate) type Writing = Box<dyn std::io::Write + Send>;

/// The bytes the libraries read or write at a time through a reader or a writer.
const IO_BUFFER: usize = 256 * 1024;

fn no_memory() -> ffmpeg::Error {
    ffmpeg::Error::Other { errno: ffi::ENOMEM }
}

/// # Safety
///
/// `opaque` is the `Reading` boxed by [`input_from`], alive while its context is; `buf` holds `size` bytes.
unsafe extern "C" fn read_shim(opaque: *mut c_void, buf: *mut u8, size: c_int) -> c_int {
    // SAFETY: by this function's contract; the libraries call it from one thread at a time.
    let reader = unsafe { &mut *opaque.cast::<Reading>() };
    let len = usize::try_from(size).unwrap_or(0);
    // SAFETY: the libraries hand a buffer of `size` bytes to fill.
    let out = unsafe { core::slice::from_raw_parts_mut(buf, len) };
    loop {
        match std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| reader.read(out))) {
            Ok(Ok(0)) => return ffi::AVERROR_EOF,
            Ok(Ok(read)) => return c_int::try_from(read).unwrap_or(size),
            Ok(Err(why)) if why.kind() == std::io::ErrorKind::Interrupted => {}
            _ => return ffi::AVERROR(ffi::EIO),
        }
    }
}

/// # Safety
///
/// `opaque` is the `Writing` boxed by [`output_to`], alive while its context is; `buf` holds `size` bytes.
unsafe extern "C" fn write_shim(opaque: *mut c_void, buf: *const u8, size: c_int) -> c_int {
    // SAFETY: by this function's contract; the libraries call it from one thread at a time.
    let writer = unsafe { &mut *opaque.cast::<Writing>() };
    let len = usize::try_from(size).unwrap_or(0);
    // SAFETY: the libraries hand `size` bytes to write.
    let bytes = unsafe { core::slice::from_raw_parts(buf, len) };
    match std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| writer.write_all(bytes))) {
        Ok(Ok(())) => size,
        _ => ffi::AVERROR(ffi::EIO),
    }
}

type ReadFn = unsafe extern "C" fn(*mut c_void, *mut u8, c_int) -> c_int;
type WriteFn = unsafe extern "C" fn(*mut c_void, *const u8, c_int) -> c_int;

/// An I/O context of the libraries over a buffer they own and an opaque box of ours.
struct Io<T: 'static> {
    avio: *mut ffi::AVIOContext,
    opaque: *mut T,
}

impl<T> Io<T> {
    fn new(
        opaque: T,
        writes: bool,
        read: Option<ReadFn>,
        write: Option<WriteFn>,
    ) -> Result<Io<T>, ffmpeg::Error> {
        // SAFETY: a plain allocation of the libraries', handed to the context, which frees or replaces it.
        let buffer = unsafe { ffi::av_malloc(IO_BUFFER) }.cast::<u8>();
        if buffer.is_null() {
            return Err(no_memory());
        }
        let opaque = Box::into_raw(Box::new(opaque));
        // SAFETY: the buffer is ours and `IO_BUFFER` long; `opaque` lives until `free`, after the context.
        let avio = unsafe {
            ffi::avio_alloc_context(
                buffer,
                IO_BUFFER as c_int,
                c_int::from(writes),
                opaque.cast(),
                read,
                write,
                None,
            )
        };
        if avio.is_null() {
            // SAFETY: neither was handed on.
            unsafe {
                ffi::av_free(buffer.cast());
                drop(Box::from_raw(opaque));
            }
            return Err(no_memory());
        }
        Ok(Io { avio, opaque })
    }

    /// # Safety
    ///
    /// The format context that used `avio` is closed, and did not free it.
    unsafe fn free(&mut self) {
        if !self.avio.is_null() {
            // SAFETY: the buffer is the one the context holds now (the libraries may have replaced it), from
            // `av_malloc`; the context is ours and no longer used by anything else.
            unsafe {
                if (*self.avio).write_flag != 0 {
                    ffi::avio_flush(self.avio);
                }
                ffi::av_freep(core::ptr::addr_of_mut!((*self.avio).buffer).cast());
                ffi::avio_context_free(&mut self.avio);
            }
        }
        if !self.opaque.is_null() {
            // SAFETY: from `Box::into_raw`, freed once, after the context that called through it.
            drop(unsafe { Box::from_raw(self.opaque) });
            self.opaque = core::ptr::null_mut();
        }
    }
}

/// An input read from a reader of this process.
pub(crate) struct IoInput {
    input: ManuallyDrop<format::context::Input>,
    io: Io<Reading>,
}

// SAFETY: the format context and the reader are reached only through this value, `Send` like the input it wraps.
unsafe impl Send for IoInput {}

impl Deref for IoInput {
    type Target = format::context::Input;
    fn deref(&self) -> &format::context::Input {
        &self.input
    }
}

impl DerefMut for IoInput {
    fn deref_mut(&mut self) -> &mut format::context::Input {
        &mut self.input
    }
}

impl Drop for IoInput {
    fn drop(&mut self) {
        // SAFETY: the input is closed first (it does not close an I/O context it was given), then the I/O context
        // and the reader it called.
        unsafe {
            ManuallyDrop::drop(&mut self.input);
            self.io.free();
        }
    }
}

/// Opens an input that reads `reader`, with `options`, and looks at its streams.
pub(crate) fn input_from(reader: Reading, options: Dictionary) -> Result<IoInput, ffmpeg::Error> {
    input_looked_at(reader, options, |_| true)
}

/// As [`input_from`], reading into its streams only when `look` says so of the container, by its reader's name.
/// Looking decodes pictures of some containers whose head already says what each stream is.
pub(crate) fn input_looked_at(
    reader: Reading,
    options: Dictionary,
    look: fn(&[u8]) -> bool,
) -> Result<IoInput, ffmpeg::Error> {
    let mut io = Io::new(reader, false, Some(read_shim), None)?;
    // SAFETY: a format context of our own, given the I/O context, which it is told not to close; on failure
    // `avformat_open_input` frees the format context, and the I/O is freed here.
    unsafe {
        let mut context = ffi::avformat_alloc_context();
        if context.is_null() {
            io.free();
            return Err(no_memory());
        }
        (*context).pb = io.avio;
        (*context).flags |= ffi::AVFMT_FLAG_CUSTOM_IO;
        let mut options = options.disown();
        let opened = ffi::avformat_open_input(
            &mut context,
            core::ptr::null(),
            core::ptr::null(),
            &mut options,
        );
        drop(Dictionary::own(options));
        if opened < 0 {
            io.free();
            return Err(ffmpeg::Error::from(opened));
        }
        let name = core::ffi::CStr::from_ptr((*(*context).iformat).name);
        let found = if look(name.to_bytes()) {
            ffi::avformat_find_stream_info(context, core::ptr::null_mut())
        } else {
            0
        };
        if found < 0 {
            ffi::avformat_close_input(&mut context);
            io.free();
            return Err(ffmpeg::Error::from(found));
        }
        Ok(IoInput {
            input: ManuallyDrop::new(format::context::Input::wrap(context)),
            io,
        })
    }
}

/// An output written to a writer of this process.
pub(crate) struct IoOutput {
    output: ManuallyDrop<format::context::Output>,
    io: Io<Writing>,
}

// SAFETY: as `IoInput`.
unsafe impl Send for IoOutput {}

impl Deref for IoOutput {
    type Target = format::context::Output;
    fn deref(&self) -> &format::context::Output {
        &self.output
    }
}

impl DerefMut for IoOutput {
    fn deref_mut(&mut self) -> &mut format::context::Output {
        &mut self.output
    }
}

impl Drop for IoOutput {
    fn drop(&mut self) {
        // SAFETY: the format context is told it has no I/O before it is freed (the bindings would close it as a
        // file's), then the I/O is flushed and freed with the writer.
        unsafe {
            (*self.output.as_mut_ptr()).pb = core::ptr::null_mut();
            ManuallyDrop::drop(&mut self.output);
            self.io.free();
        }
    }
}

/// An output of the container the libraries name `format` (`mpegts`, `mp4`, `matroska`), written to `writer`.
pub(crate) fn output_to(writer: Writing, format: &str) -> Result<IoOutput, ffmpeg::Error> {
    let named = alloc::ffi::CString::new(format).map_err(|_| ffmpeg::Error::InvalidData)?;
    let mut io = Io::new(writer, true, None, Some(write_shim))?;
    // SAFETY: a format context of our own, given the I/O context, which it is told is a custom one.
    unsafe {
        let mut context = core::ptr::null_mut();
        let made = ffi::avformat_alloc_output_context2(
            &mut context,
            core::ptr::null(),
            named.as_ptr(),
            core::ptr::null(),
        );
        if made < 0 || context.is_null() {
            io.free();
            return Err(ffmpeg::Error::from(made.min(-1)));
        }
        (*context).pb = io.avio;
        (*context).flags |= ffi::AVFMT_FLAG_CUSTOM_IO;
        Ok(IoOutput {
            output: ManuallyDrop::new(format::context::Output::wrap(context)),
            io,
        })
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The libraries' reference-counted packets and frames, as units: the unit holds a reference, `share` takes another,
// and releasing it gives it back. Nothing is copied either way for what the libraries made.

/// The owner of every unit over a packet: its token is the `AVPacket`.
#[derive(Debug)]
pub(crate) struct Packets;

/// The owner of every unit over a frame: its token is a boxed [`HeldFrame`].
#[derive(Debug)]
pub(crate) struct Frames;

/// A frame and the detail its unit points at.
struct HeldFrame {
    frame: *mut ffi::AVFrame,
    detail: [u8; 16],
}

static PACKETS: LazyLock<Arc<Packets>> = LazyLock::new(|| Arc::new(Packets));
static FRAMES: LazyLock<Arc<Frames>> = LazyLock::new(|| Arc::new(Frames));

impl Owner for Packets {
    fn release(&self, unit: &RawUnit) {
        let mut packet = unit.token as *mut ffi::AVPacket;
        // SAFETY: the token is the packet `packet_unit` or `share` allocated for this unit, freed once, here.
        unsafe { ffi::av_packet_free(&mut packet) };
    }

    fn share(&self, unit: &RawUnit) -> Option<RawUnit> {
        // SAFETY: the unit is held, so its packet is alive; a clone is a new reference on the same buffer.
        let clone = unsafe { ffi::av_packet_clone(unit.token as *const ffi::AVPacket) };
        if clone.is_null() {
            return None;
        }
        let mut shared = *unit;
        shared.token = clone as u64;
        Some(shared)
    }
}

impl Owner for Frames {
    fn release(&self, unit: &RawUnit) {
        // SAFETY: the token is the box `frame_unit` or `share` made for this unit, freed once, here.
        let mut held = unsafe { Box::from_raw(unit.token as *mut HeldFrame) };
        // SAFETY: the frame is the box's own reference.
        unsafe { ffi::av_frame_free(&mut held.frame) };
    }

    fn share(&self, unit: &RawUnit) -> Option<RawUnit> {
        // SAFETY: the unit is held, so its box and frame are alive.
        let held = unsafe { &*(unit.token as *const HeldFrame) };
        // SAFETY: a clone is a new reference on the same buffers (or the same surface).
        let clone = unsafe { ffi::av_frame_clone(held.frame) };
        if clone.is_null() {
            return None;
        }
        let shared_held = Box::into_raw(Box::new(HeldFrame {
            frame: clone,
            detail: held.detail,
        }));
        let mut shared = *unit;
        shared.token = shared_held as u64;
        if !shared.detail.is_null() {
            // SAFETY: the new box is alive until this unit is released.
            shared.detail = unsafe { (*shared_held).detail.as_ptr() };
        }
        Some(shared)
    }
}

fn is_ours<O>(unit: &Unit, owner: &Arc<O>) -> bool {
    unit.raw().ctx.cast_const() == Arc::as_ptr(owner).cast::<c_void>()
}

/// `packet` as a unit: placed at its presentation time, handled in its decoding order, read-only. `packet` is left
/// empty.
pub(crate) fn packet_unit(packet: &mut ffmpeg::Packet) -> Option<Unit> {
    // SAFETY: a new packet takes the reference `packet` held (made reference-counted first), leaving it empty.
    unsafe {
        let source = packet.as_mut_ptr();
        if ffi::av_packet_make_refcounted(source) < 0 {
            return None;
        }
        let held = ffi::av_packet_alloc();
        if held.is_null() {
            return None;
        }
        ffi::av_packet_move_ref(held, source);
        let size = u64::try_from((*held).size).unwrap_or(0);
        let mut raw = RawUnit::EMPTY;
        raw.parts[0] = Part {
            ptr: (*held).data,
            offset: 0,
            len: size,
            capacity: size,
            stride: 0,
        };
        raw.part_count = 1;
        raw.buffer = buffer::MEMORY;
        let pts = (*held).pts;
        let dts = (*held).dts;
        raw.start = if pts == ffi::AV_NOPTS_VALUE { dts } else { pts };
        raw.order = if dts == ffi::AV_NOPTS_VALUE {
            raw.start
        } else {
            dts
        };
        raw.length = u64::try_from((*held).duration).unwrap_or(0);
        if (*held).flags & ffi::AV_PKT_FLAG_KEY != 0 {
            raw.flags |= flags::BEGINS;
        }
        raw.token = held as u64;
        // SAFETY: the packet's data is valid for `size` bytes while this reference is held, and is not written.
        Some(Unit::owned_by(&PACKETS, raw))
    }
}

/// The packet a unit holds, as a new reference when the unit is one of ours; a copy of its bytes (padded as the
/// libraries want) otherwise. Placed where the unit says.
pub(crate) fn packet_of(unit: &Unit) -> ffmpeg::Packet {
    if is_ours(unit, &PACKETS) {
        let mut packet = ffmpeg::Packet::empty();
        // SAFETY: the unit is held, so its packet is alive; the new reference is the empty packet's.
        let made = unsafe {
            ffi::av_packet_ref(
                packet.as_mut_ptr(),
                unit.raw().token as *const ffi::AVPacket,
            )
        };
        if made >= 0 {
            // Whoever held the unit may have moved its place: the unit's word is what holds.
            packet.set_pts(Some(unit.start()));
            packet.set_dts(Some(unit.order()));
            return packet;
        }
    }
    let mut packet = ffmpeg::Packet::copy(unit.bytes(0).unwrap_or(&[]));
    packet.set_pts(Some(unit.start()));
    packet.set_dts(Some(unit.order()));
    packet.set_duration(i64::try_from(unit.length()).unwrap_or(0));
    if unit.flags() & flags::BEGINS != 0 {
        packet.set_flags(ffmpeg::packet::Flags::KEY);
    }
    packet
}

/// `packet` with other `bytes`: its times and what is said of it stay.
pub(crate) fn packet_with(packet: &ffmpeg::Packet, bytes: &[u8]) -> ffmpeg::Packet {
    let mut made = ffmpeg::Packet::copy(bytes);
    made.set_pts(packet.pts());
    made.set_dts(packet.dts());
    made.set_duration(packet.duration());
    made.set_flags(packet.flags());
    made
}

/// The rows of plane `at` of a picture of `format` and `height`.
fn rows_of(format: ffi::AVPixelFormat, at: usize, height: c_int) -> c_int {
    // SAFETY: a lookup in the libraries' static table; null for a format they do not know.
    let described = unsafe { ffi::av_pix_fmt_desc_get(format) };
    if described.is_null() || at == 0 || at == 3 {
        return height;
    }
    // SAFETY: not null, a static entry.
    let shift = c_int::from(unsafe { (*described).log2_chroma_h });
    (height + (1 << shift) - 1) >> shift
}

/// Whether the frame is a device's surface.
pub(crate) fn on_device(frame: &frame::Video) -> bool {
    // SAFETY: a plain read of the frame's field.
    unsafe { !(*frame.as_ptr()).hw_frames_ctx.is_null() }
}

/// What a frame says of itself, as a unit's detail.
fn detail_of(frame: *const ffi::AVFrame) -> [u8; 16] {
    // SAFETY: the caller's frame is alive; plain fields are read.
    let (kind, frame_flags, repeat, duration, errors) = unsafe {
        (
            (*frame).pict_type,
            (*frame).flags,
            (*frame).repeat_pict,
            (*frame).duration,
            (*frame).decode_error_flags,
        )
    };
    let detail = PictureDetail {
        kind: match kind {
            ffi::AVPictureType::AV_PICTURE_TYPE_I => 1,
            ffi::AVPictureType::AV_PICTURE_TYPE_P => 2,
            ffi::AVPictureType::AV_PICTURE_TYPE_B => 3,
            _ => 0,
        },
        interlaced: u8::from(frame_flags & ffi::AV_FRAME_FLAG_INTERLACED != 0),
        top_first: u8::from(frame_flags & ffi::AV_FRAME_FLAG_TOP_FIELD_FIRST != 0),
        repeat: u8::try_from(repeat.max(0)).unwrap_or(u8::MAX),
        damaged: u8::from(errors != 0 || frame_flags & ffi::AV_FRAME_FLAG_CORRUPT != 0),
        reserved: [0; 3],
        duration,
    };
    let mut bytes = [0u8; 16];
    detail.write(&mut bytes);
    bytes
}

/// The parts of a frame: a picture's planes (a surface: the device's texture and its index), or sound's channels
/// when planar (at most four), else one part. Answers the buffer kind and the count; `None` when they do not fit.
///
/// # Safety
///
/// `frame` is a live frame.
unsafe fn parts_of(
    frame: *const ffi::AVFrame,
    picture: bool,
    parts: &mut [Part; 4],
) -> Option<(u8, u8)> {
    // SAFETY: by this function's contract; plain fields and the frame's own plane pointers are read.
    unsafe {
        if picture {
            if !(*frame).hw_frames_ctx.is_null() {
                parts[0] = match pixel_of((*frame).format) {
                    // `surface::D3D11`: the array texture, and the picture's slice in it.
                    ffi::AVPixelFormat::AV_PIX_FMT_D3D11 => Part {
                        ptr: (*frame).data[0],
                        offset: (*frame).data[1] as u64,
                        ..Part::EMPTY
                    },
                    // `surface::CVPIXELBUFFER`: the `CVPixelBufferRef`, which Video Toolbox's frames hold in
                    // `data[3]`.
                    ffi::AVPixelFormat::AV_PIX_FMT_VIDEOTOOLBOX => Part {
                        ptr: (*frame).data[3],
                        ..Part::EMPTY
                    },
                    // `ffmpeg.<device>`: FFmpeg's own frame, read by its steps alone through the unit's frame; part
                    // 0 names the device's object where the libraries put it (`data[0]`, else `data[3]`).
                    _ => Part {
                        ptr: if (*frame).data[0].is_null() {
                            (*frame).data[3]
                        } else {
                            (*frame).data[0]
                        },
                        ..Part::EMPTY
                    },
                };
                return Some((buffer::SURFACE, 1));
            }
            let format = pixel_of((*frame).format);
            let mut count = 0u8;
            for (at, part) in parts.iter_mut().enumerate() {
                if (*frame).data[at].is_null() {
                    break;
                }
                let stride = (*frame).linesize[at];
                if stride <= 0 {
                    return None;
                }
                let rows = rows_of(format, at, (*frame).height);
                let len = u64::try_from(stride).ok()? * u64::try_from(rows).ok()?;
                *part = Part {
                    ptr: (*frame).data[at],
                    offset: 0,
                    len,
                    capacity: len,
                    stride: stride as u64,
                };
                count += 1;
            }
            return Some((buffer::MEMORY, count));
        }
        let format = sample_of((*frame).format);
        let bytes = ffi::av_get_bytes_per_sample(format);
        let channels = (*frame).ch_layout.nb_channels;
        let samples = (*frame).nb_samples;
        if ffi::av_sample_fmt_is_planar(format) != 0 {
            if !(1..=4).contains(&channels) {
                return None;
            }
            let len = u64::try_from(bytes * samples).ok()?;
            for (at, part) in parts.iter_mut().enumerate().take(channels as usize) {
                *part = Part {
                    ptr: *(*frame).extended_data.add(at),
                    offset: 0,
                    len,
                    capacity: len,
                    stride: 0,
                };
            }
            return Some((buffer::MEMORY, channels as u8));
        }
        let len = u64::try_from(bytes * samples * channels).ok()?;
        parts[0] = Part {
            ptr: (*frame).data[0],
            offset: 0,
            len,
            capacity: len,
            stride: 0,
        };
        Some((buffer::MEMORY, 1))
    }
}

fn pixel_of(format: c_int) -> ffi::AVPixelFormat {
    // SAFETY: a frame the libraries made names its format by a value of this enumeration (`NONE` included).
    unsafe { core::mem::transmute::<c_int, ffi::AVPixelFormat>(format) }
}

fn sample_of(format: c_int) -> ffi::AVSampleFormat {
    // SAFETY: as `pixel_of`, for the formats of samples the libraries made.
    unsafe { core::mem::transmute::<c_int, ffi::AVSampleFormat>(format) }
}

/// Moves `frame`'s reference into a unit, leaving `frame` empty to be filled again. `None` when its parts do not
/// fit a unit (a planar sound of more than four channels).
fn frame_unit(frame: *mut ffi::AVFrame, picture: bool) -> Option<Unit> {
    let mut raw = RawUnit::EMPTY;
    // SAFETY: `frame` is a live frame of the caller's, borrowed mutably.
    let (kind, count) = unsafe { parts_of(frame, picture, &mut raw.parts)? };
    raw.buffer = kind;
    raw.part_count = count;
    if kind == buffer::SURFACE {
        raw.surface = 1;
    }
    // SAFETY: the reference moves into a new frame of ours, kept in a box until the unit is released.
    unsafe {
        let held_frame = ffi::av_frame_alloc();
        if held_frame.is_null() {
            return None;
        }
        ffi::av_frame_move_ref(held_frame, frame);
        let held = Box::into_raw(Box::new(HeldFrame {
            frame: held_frame,
            detail: if picture {
                detail_of(held_frame)
            } else {
                [0; 16]
            },
        }));
        let pts = (*held_frame).pts;
        raw.start = if pts == ffi::AV_NOPTS_VALUE {
            (*held_frame).best_effort_timestamp
        } else {
            pts
        };
        raw.order = raw.start;
        raw.length = u64::try_from((*held_frame).duration).unwrap_or(0);
        if picture {
            raw.detail = (*held).detail.as_ptr();
            raw.detail_len = 16;
            if (*held_frame).flags & ffi::AV_FRAME_FLAG_KEY != 0 {
                raw.flags |= flags::BEGINS;
            }
        } else {
            raw.flags |= flags::BEGINS;
        }
        raw.token = held as u64;
        // SAFETY: the planes and the detail are valid while the frame's reference and its box are held, and are
        // not written (the unit is not writable).
        Some(Unit::owned_by(&FRAMES, raw))
    }
}

/// The layout of a format that FFmpeg keeps apart from it only to say full range; `None` for any other format.
pub(crate) fn plain_of(format: format::Pixel) -> Option<format::Pixel> {
    Some(match format {
        format::Pixel::YUVJ411P => format::Pixel::YUV411P,
        format::Pixel::YUVJ420P => format::Pixel::YUV420P,
        format::Pixel::YUVJ422P => format::Pixel::YUV422P,
        format::Pixel::YUVJ440P => format::Pixel::YUV440P,
        format::Pixel::YUVJ444P => format::Pixel::YUV444P,
        _ => return None,
    })
}

/// Has `frame` say full range by its range, and not by a format of its own.
fn make_plain(frame: &mut frame::Video) {
    if let Some(plain) = plain_of(frame.format()) {
        frame.set_format(plain);
        frame.set_color_range(ffmpeg::color::Range::JPEG);
    }
}

/// A decoded or filtered picture as a unit; `frame` is left empty.
pub(crate) fn picture_unit(frame: &mut frame::Video) -> Option<Unit> {
    make_plain(frame);
    // SAFETY: the frame is ours, borrowed mutably.
    frame_unit(unsafe { frame.as_mut_ptr() }, true)
}

/// Decoded sound as a unit; `frame` is left empty.
pub(crate) fn sound_unit(frame: &mut frame::Audio) -> Option<Unit> {
    // SAFETY: the frame is ours, borrowed mutably.
    frame_unit(unsafe { frame.as_mut_ptr() }, false)
}

/// # Safety
///
/// `opaque` is a `Box<Unit>` from `Box::into_raw` in [`wrap_planes`], freed once, when the libraries let go.
unsafe extern "C" fn give_unit_back(opaque: *mut c_void, _data: *mut u8) {
    // SAFETY: by this function's contract.
    drop(unsafe { Box::from_raw(opaque.cast::<Unit>()) });
}

/// Points `frame`'s planes at a unit's memory parts and hands the unit to the frame's buffer, which gives it back
/// when the libraries let go of the last reference. No copy.
///
/// # Safety
///
/// `frame` is a live, empty frame of the caller's.
unsafe fn wrap_planes(frame: *mut ffi::AVFrame, unit: Unit, planes: usize) -> bool {
    if unit.parts().len() < planes || unit.buffer() != buffer::MEMORY {
        return false;
    }
    let mut parts = [Part::EMPTY; 4];
    parts[..planes].copy_from_slice(&unit.parts()[..planes]);
    let first = parts[0];
    let boxed = Box::into_raw(Box::new(unit));
    // SAFETY: the parts are the unit's memory, valid while it is held, which the buffer does until it is freed;
    // the buffer is made read-only, so a filter that would write copies first.
    unsafe {
        let made = ffi::av_buffer_create(
            first.ptr,
            usize::try_from(first.len).unwrap_or(0),
            Some(give_unit_back),
            boxed.cast(),
            ffi::AV_BUFFER_FLAG_READONLY,
        );
        if made.is_null() {
            drop(Box::from_raw(boxed));
            return false;
        }
        (*frame).buf[0] = made;
        for (at, part) in parts.iter().take(planes).enumerate() {
            (*frame).data[at] = part.ptr;
            let stride = if part.stride == 0 {
                part.len
            } else {
                part.stride
            };
            (*frame).linesize[at] = c_int::try_from(stride).unwrap_or(0);
        }
        (*frame).extended_data = (*frame).data.as_mut_ptr();
    }
    true
}

/// A new reference on the frame of a unit of ours.
///
/// # Safety
///
/// `unit` is one of [`FRAMES`]'s, and `into` a live empty frame.
unsafe fn ref_of(unit: &Unit, into: *mut ffi::AVFrame) -> bool {
    // SAFETY: by this function's contract the box and its frame are alive while the unit is held.
    unsafe {
        let held = &*(unit.raw().token as *const HeldFrame);
        if ffi::av_frame_ref(into, held.frame) < 0 {
            return false;
        }
        // Whoever held the unit may have moved its place: the unit's word is what holds.
        (*into).pts = unit.start();
        true
    }
}

/// The picture a unit holds: a new reference when it is one of ours, else a frame over its memory planes (no copy)
/// of `format` and size. Placed where the unit says.
pub(crate) fn picture_of(
    unit: Unit,
    format: format::Pixel,
    width: u32,
    height: u32,
) -> Option<frame::Video> {
    let mut frame = frame::Video::empty();
    if is_ours(&unit, &FRAMES) {
        // SAFETY: the unit is one of ours; the frame is new.
        return unsafe { ref_of(&unit, frame.as_mut_ptr()) }.then_some(frame);
    }
    // SAFETY: a lookup in the libraries' static table of formats; an error is below 0.
    let planes = unsafe { ffi::av_pix_fmt_count_planes(format.into()) };
    let planes = usize::try_from(planes).ok()?;
    let start = unit.start();
    // SAFETY: the empty frame is ours; its size, format and time are plain fields.
    unsafe {
        let raw = frame.as_mut_ptr();
        (*raw).width = c_int::try_from(width).ok()?;
        (*raw).height = c_int::try_from(height).ok()?;
        (*raw).format = ffi::AVPixelFormat::from(format) as c_int;
        (*raw).pts = start;
        if !wrap_planes(raw, unit, planes) {
            return None;
        }
    }
    Some(frame)
}

/// The sound a unit holds: a new reference when it is one of ours, else a frame over its memory (no copy) of
/// `format`, `channels` on `speakers` (else their usual layout), `rate` and `samples`.
pub(crate) fn sound_of(
    unit: Unit,
    format: format::Sample,
    (channels, speakers): (u32, Option<&[alloc::string::String]>),
    rate: u32,
    samples: usize,
) -> Option<frame::Audio> {
    let mut frame = frame::Audio::empty();
    if is_ours(&unit, &FRAMES) {
        // SAFETY: the unit is one of ours; the frame is new.
        return unsafe { ref_of(&unit, frame.as_mut_ptr()) }.then_some(frame);
    }
    let planes = if format.is_planar() {
        channels as usize
    } else {
        1
    };
    let start = unit.start();
    // SAFETY: as in `picture_of`; the channel layout is the libraries' default for the count.
    unsafe {
        let raw = frame.as_mut_ptr();
        (*raw).format = ffi::AVSampleFormat::from(format) as c_int;
        (*raw).nb_samples = c_int::try_from(samples).ok()?;
        (*raw).sample_rate = c_int::try_from(rate).ok()?;
        fill_layout(&mut (*raw).ch_layout, speakers, channels);
        (*raw).pts = start;
        if !wrap_planes(raw, unit, planes) {
            return None;
        }
    }
    Some(frame)
}

// ---------------------------------------------------------------------------------------------------------------
// Devices: a device context of the libraries, a decoder told to use it, an encoder fed its surfaces, and the copy
// back to memory.

/// One device the libraries opened: D3D11, CUDA, VA-API, QSV, VideoToolbox, D3D12, MediaCodec, Vulkan.
#[derive(Debug)]
pub(crate) struct Device {
    context: *mut ffi::AVBufferRef,
    kind: ffi::AVHWDeviceType,
}

// SAFETY: a device context of the libraries is reference-counted and may be used from any thread (each API locks
// what it must); this value only holds a reference.
unsafe impl Send for Device {}
// SAFETY: as above.
unsafe impl Sync for Device {}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: our one reference, given back once.
        unsafe { ffi::av_buffer_unref(&mut self.context) };
    }
}

impl Device {
    /// Opens the device the libraries name `kind` (`d3d11va`, `cuda`, `vaapi`, `qsv`, `videotoolbox`, `d3d12va`,
    /// `mediacodec`, `vulkan`): the system's first, or the one `which` names.
    pub(crate) fn open(kind: &str, which: Option<&str>) -> Result<Device, String> {
        if let Some(why) = which.and_then(crate::hardware::no_such_device) {
            return Err(why);
        }
        let named = alloc::ffi::CString::new(kind).map_err(|_| "a device kind with a NUL")?;
        // Quick Sync reads the name it is given as which implementation to take: the device it runs on is its
        // `child_device`.
        let (which, child) = match which {
            Some(node) if kind == "qsv" => (Some("hw_any"), Some(node)),
            which => (which, None),
        };
        let child = child
            .map(alloc::ffi::CString::new)
            .transpose()
            .map_err(|_| "a device name with a NUL")?;
        let which = which
            .map(alloc::ffi::CString::new)
            .transpose()
            .map_err(|_| "a device name with a NUL")?;
        // SAFETY: a lookup by a NUL-ended name, then a context made into our pointer, from NUL-ended strings that
        // outlive the call; the options are ours, copied into by the set and freed after it.
        unsafe {
            let kind_of = ffi::av_hwdevice_find_type_by_name(named.as_ptr());
            if kind_of == ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_NONE {
                return Err(format!("this build of the libraries has no `{kind}`"));
            }
            let mut context = core::ptr::null_mut();
            let mut options = core::ptr::null_mut();
            if let Some(child) = &child {
                ffi::av_dict_set(&mut options, c"child_device".as_ptr(), child.as_ptr(), 0);
            }
            let made = ffi::av_hwdevice_ctx_create(
                &mut context,
                kind_of,
                which
                    .as_ref()
                    .map_or(core::ptr::null(), |which| which.as_ptr()),
                options,
                0,
            );
            ffi::av_dict_free(&mut options);
            if made < 0 {
                return Err(format!(
                    "`{kind}` did not open: {}",
                    ffmpeg::Error::from(made)
                ));
            }
            let device = Device {
                context,
                kind: kind_of,
            };
            if kind_of == ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA {
                // A receiver uses the device's immediate context from threads of its own, and holds the same lock
                // around its sequences as the libraries do around theirs.
                device.protect();
                device.share_lock();
            }
            Ok(device)
        }
    }

    /// Makes the libraries lock a D3D11 device with `ID3D11Multithread::Enter` and `Leave` (recursive, as they
    /// ask), the lock `surface::D3D11` tells a receiver to hold, in place of the mutex of their own they made when
    /// the device opened, which is closed.
    fn share_lock(&self) {
        let device = self.d3d11();
        if device.is_null() {
            return;
        }
        // SAFETY: a D3D11 device context's `hwctx` is FFmpeg's `AVD3D11VADeviceContext`; nothing else uses the
        // context yet (it was made just now), so its lock is changed while nobody holds it. The multithread
        // interface is the device's, alive as long as the device the context holds; the mutex closed is the one
        // FFmpeg made for its default lock, which nothing names any more.
        unsafe {
            let multithread = d3d11::multithread(device);
            if multithread.is_null() {
                return;
            }
            let hwctx = (*(*self.context).data.cast::<ffi::AVHWDeviceContext>())
                .hwctx
                .cast::<D3d11Device>();
            let made_its_own = (*hwctx).lock.is_some() && (*hwctx).lock_ctx != multithread;
            let own = (*hwctx).lock_ctx;
            (*hwctx).lock = Some(d3d11_enter);
            (*hwctx).unlock = Some(d3d11_leave);
            (*hwctx).lock_ctx = multithread;
            if made_its_own {
                d3d11::close_handle(own);
            }
        }
    }

    /// A receiver's turn on a D3D11 device, as `surface::D3D11` asks: it holds `ID3D11Multithread::Enter`, sets a
    /// viewport of its own, draws, yields, reads the viewport back and puts the old one back, then leaves. Answers
    /// whether it found its own state; `None` for another kind.
    #[cfg(test)]
    pub(crate) fn receiver_turn_for_test(&self, round: u32) -> Option<bool> {
        use core::sync::atomic::Ordering;
        let device = self.d3d11();
        if device.is_null() {
            return None;
        }
        // SAFETY: as in `share_lock`; the immediate context is the context's own, used here only inside the lock.
        unsafe {
            let hwctx = (*(*self.context).data.cast::<ffi::AVHWDeviceContext>())
                .hwctx
                .cast::<D3d11Device>();
            let context = (*hwctx).device_context;
            let multithread = d3d11::multithread(device);
            if multithread.is_null() || context.is_null() {
                return None;
            }
            d3d11::enter(multithread);
            lock_seen::HELD.store(multithread, Ordering::SeqCst);
            #[allow(clippy::cast_precision_loss)]
            let mine = [round as f32, 1.0, 16.0, 16.0, 0.0, 1.0];
            let before = d3d11::viewport(context);
            d3d11::set_viewport(context, &mine);
            d3d11::draw_nothing(context);
            for _ in 0..64 {
                std::thread::yield_now();
            }
            let found = d3d11::viewport(context);
            d3d11::set_viewport(context, &before);
            lock_seen::HELD.store(core::ptr::null_mut(), Ordering::SeqCst);
            d3d11::leave(multithread);
            Some(found == mine)
        }
    }

    /// The `ID3D11Device*` of a D3D11 device; null for any other.
    fn d3d11(&self) -> *mut c_void {
        if self.kind != ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA {
            return core::ptr::null_mut();
        }
        // SAFETY: a D3D11 device context's `hwctx` is FFmpeg's `AVD3D11VADeviceContext`, whose first field is the
        // device; the context is alive while this holds its reference.
        unsafe { d3d11_device_of((*self.context).data.cast::<ffi::AVHWDeviceContext>()) }
    }

    fn protect(&self) {
        let device = self.d3d11();
        if !device.is_null() {
            // SAFETY: a live device of ours.
            unsafe { d3d11::set_protected(device) };
        }
    }

    /// Whether a D3D11 device is multithread protected; `None` for another kind.
    #[cfg(test)]
    pub(crate) fn protected(&self) -> Option<bool> {
        let device = self.d3d11();
        // SAFETY: a live device of ours.
        (!device.is_null()).then(|| unsafe { d3d11::is_protected(device) })
    }

    /// The device as a picture's description says it ([`cibucan_media::surface`]): a D3D11 adapter's LUID.
    #[cfg(test)]
    pub(crate) fn named(&self) -> Option<alloc::string::String> {
        let device = self.d3d11();
        // SAFETY: a live device of ours.
        (!device.is_null())
            .then(|| unsafe { d3d11::luid(device) })
            .flatten()
    }

    /// The surface format `codec` decodes to on this device, if it can.
    pub(crate) fn decodes(&self, codec: &ffmpeg::Codec) -> Option<format::Pixel> {
        surface_on(codec, self.kind)
    }
}

/// The surface format `codec` decodes to on a device of the libraries' type `kind`, if this build can.
fn surface_on(codec: &ffmpeg::Codec, kind: ffi::AVHWDeviceType) -> Option<format::Pixel> {
    // SAFETY: the codec's static table of hardware configurations, read until it ends.
    unsafe {
        let mut at = 0;
        loop {
            let config = ffi::avcodec_get_hw_config(codec.as_ptr(), at);
            if config.is_null() {
                return None;
            }
            if (*config).device_type == kind
                && (*config).methods & ffi::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as c_int != 0
            {
                return Some(format::Pixel::from((*config).pix_fmt));
            }
            at += 1;
        }
    }
}

/// Whether this build's `codec` has a way onto a device the libraries name `kind`: asked of it, no device opened.
pub(crate) fn decodes_onto(codec: &ffmpeg::Codec, kind: &str) -> bool {
    let Ok(named) = alloc::ffi::CString::new(kind) else {
        return false;
    };
    // SAFETY: a lookup in the libraries' static table of device types by a string ended by a NUL.
    let kind = unsafe { ffi::av_hwdevice_find_type_by_name(named.as_ptr()) };
    kind != ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_NONE && surface_on(codec, kind).is_some()
}

/// FFmpeg 8.1's `AVD3D11VADeviceContext`, as far as read here: the bindings carry no Direct3D header.
#[repr(C)]
struct D3d11Device {
    device: *mut c_void,
    device_context: *mut c_void,
    video_device: *mut c_void,
    video_context: *mut c_void,
    lock: Option<unsafe extern "C" fn(*mut c_void)>,
    unlock: Option<unsafe extern "C" fn(*mut c_void)>,
    lock_ctx: *mut c_void,
}

/// What a test sees of the one lock of a D3D11 device: the times FFmpeg took one, the one a receiver of the test's
/// holds now, and the times FFmpeg took that one while the receiver held it (none, when it is one lock). Other tests
/// have devices of their own, whose locks are others.
#[cfg(test)]
pub(crate) mod lock_seen {
    use core::ffi::c_void;
    use core::sync::atomic::{AtomicPtr, AtomicU64};

    pub(crate) static TAKEN: AtomicU64 = AtomicU64::new(0);
    pub(crate) static HELD: AtomicPtr<c_void> = AtomicPtr::new(core::ptr::null_mut());
    pub(crate) static OVERLAPS: AtomicU64 = AtomicU64::new(0);
}

/// FFmpeg's lock of a D3D11 device made the device's own: `ID3D11Multithread::Enter`, which a receiver holds too.
///
/// # Safety
///
/// `lock_ctx` is the device's `ID3D11Multithread`, alive while the device is.
unsafe extern "C" fn d3d11_enter(lock_ctx: *mut c_void) {
    // SAFETY: by this function's contract.
    unsafe { d3d11::enter(lock_ctx) };
    #[cfg(test)]
    {
        use core::sync::atomic::Ordering;
        lock_seen::TAKEN.fetch_add(1, Ordering::SeqCst);
        if lock_seen::HELD.load(Ordering::SeqCst) == lock_ctx {
            lock_seen::OVERLAPS.fetch_add(1, Ordering::SeqCst);
        }
    }
}

/// `ID3D11Multithread::Leave`.
///
/// # Safety
///
/// As [`d3d11_enter`], entered before on this thread.
unsafe extern "C" fn d3d11_leave(lock_ctx: *mut c_void) {
    // SAFETY: by this function's contract.
    unsafe { d3d11::leave(lock_ctx) };
}

/// FFmpeg 8.1's `AVD3D11VAFramesContext`.
#[repr(C)]
struct D3d11Frames {
    texture: *mut c_void,
    bind_flags: u32,
    misc_flags: u32,
    texture_infos: *mut c_void,
}

/// `D3D11_BIND_SHADER_RESOURCE`.
const BIND_SHADER_RESOURCE: u32 = 0x8;

/// # Safety
///
/// `context` is a live device context of the D3D11 kind.
unsafe fn d3d11_device_of(context: *const ffi::AVHWDeviceContext) -> *mut c_void {
    // SAFETY: by this function's contract its `hwctx` is an `AVD3D11VADeviceContext`.
    unsafe {
        let hwctx = (*context).hwctx.cast::<D3d11Device>();
        if hwctx.is_null() {
            core::ptr::null_mut()
        } else {
            (*hwctx).device
        }
    }
}

/// The few slots of Direct3D 11 and DXGI read here, by their place in each interface's table.
#[cfg(windows)]
mod d3d11 {
    use core::ffi::c_void;

    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);

    const IID_IDXGI_DEVICE: Guid = Guid(
        0x54ec_77fa,
        0x1377,
        0x44e6,
        [0x8c, 0x32, 0x88, 0xfd, 0x5f, 0x44, 0xc8, 0x4c],
    );
    const IID_ID3D11_MULTITHREAD: Guid = Guid(
        0x9b7e_4e00,
        0x342c,
        0x4106,
        [0xa1, 0x9f, 0x4f, 0x27, 0x04, 0xf6, 0x89, 0xf0],
    );

    /// `DXGI_ADAPTER_DESC`.
    #[repr(C)]
    struct AdapterDesc {
        description: [u16; 128],
        vendor: u32,
        device: u32,
        subsystem: u32,
        revision: u32,
        video_memory: usize,
        system_memory: usize,
        shared_memory: usize,
        luid_low: u32,
        luid_high: i32,
    }

    type QueryInterface =
        unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32;
    type Release = unsafe extern "system" fn(*mut c_void) -> u32;
    type GetAdapter = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32;
    type GetDesc = unsafe extern "system" fn(*mut c_void, *mut AdapterDesc) -> i32;
    type SetProtected = unsafe extern "system" fn(*mut c_void, i32) -> i32;
    #[cfg(test)]
    type GetProtected = unsafe extern "system" fn(*mut c_void) -> i32;

    /// Slot `at` of a COM object's table.
    ///
    /// # Safety
    ///
    /// `object` is a live COM object whose interface has a slot of type `F` at `at`.
    unsafe fn slot<F: Copy>(object: *mut c_void, at: usize) -> F {
        // SAFETY: by this function's contract: the object's first field is its table of function pointers.
        unsafe {
            let table = *object.cast::<*const *const c_void>();
            core::mem::transmute_copy::<*const c_void, F>(&*table.add(at))
        }
    }

    /// Another interface of `object`, to be released; null when it has none.
    ///
    /// # Safety
    ///
    /// `object` is a live COM object.
    unsafe fn query(object: *mut c_void, iid: &Guid) -> *mut c_void {
        let mut out = core::ptr::null_mut();
        // SAFETY: by this function's contract; `QueryInterface` is slot 0 of every interface.
        let found = unsafe { slot::<QueryInterface>(object, 0)(object, iid, &mut out) };
        if found < 0 {
            core::ptr::null_mut()
        } else {
            out
        }
    }

    /// # Safety
    ///
    /// `object` is a live COM object this code holds a reference of.
    unsafe fn release(object: *mut c_void) {
        // SAFETY: by this function's contract; `Release` is slot 2.
        unsafe { slot::<Release>(object, 2)(object) };
    }

    /// Makes `device` multithread protected (`ID3D11Multithread::SetMultithreadProtected(TRUE)`, slot 5).
    ///
    /// # Safety
    ///
    /// `device` is a live `ID3D11Device`.
    pub(super) unsafe fn set_protected(device: *mut c_void) {
        // SAFETY: by this function's contract; the interface found is released once.
        unsafe {
            let multithread = query(device, &IID_ID3D11_MULTITHREAD);
            if !multithread.is_null() {
                slot::<SetProtected>(multithread, 5)(multithread, 1);
                release(multithread);
            }
        }
    }

    /// Whether `device` is multithread protected (`GetMultithreadProtected`, slot 6).
    ///
    /// # Safety
    ///
    /// As [`set_protected`].
    #[cfg(test)]
    pub(super) unsafe fn is_protected(device: *mut c_void) -> bool {
        // SAFETY: as `set_protected`.
        unsafe {
            let multithread = query(device, &IID_ID3D11_MULTITHREAD);
            if multithread.is_null() {
                return false;
            }
            let protected = slot::<GetProtected>(multithread, 6)(multithread) != 0;
            release(multithread);
            protected
        }
    }

    type EnterLeave = unsafe extern "system" fn(*mut c_void);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    /// The device's `ID3D11Multithread`, not held: it lives as long as the device. Null when it has none.
    ///
    /// # Safety
    ///
    /// As [`set_protected`].
    pub(super) unsafe fn multithread(device: *mut c_void) -> *mut c_void {
        // SAFETY: as `set_protected`; the reference the query took is given back at once, the interface being
        // the device's own.
        unsafe {
            let multithread = query(device, &IID_ID3D11_MULTITHREAD);
            if !multithread.is_null() {
                release(multithread);
            }
            multithread
        }
    }

    /// `ID3D11Multithread::Enter` (slot 3): the device's critical section, recursive.
    ///
    /// # Safety
    ///
    /// `multithread` is a live `ID3D11Multithread`.
    pub(super) unsafe fn enter(multithread: *mut c_void) {
        // SAFETY: by this function's contract.
        unsafe { slot::<EnterLeave>(multithread, 3)(multithread) };
    }

    /// `ID3D11Multithread::Leave` (slot 4).
    ///
    /// # Safety
    ///
    /// As [`enter`], entered before on this thread.
    pub(super) unsafe fn leave(multithread: *mut c_void) {
        // SAFETY: by this function's contract.
        unsafe { slot::<EnterLeave>(multithread, 4)(multithread) };
    }

    /// Closes a handle of the system's that nothing uses any more.
    ///
    /// # Safety
    ///
    /// `handle` is a handle no one will use again, or null or `INVALID_HANDLE_VALUE`.
    pub(super) unsafe fn close_handle(handle: *mut c_void) {
        if handle.is_null() || handle as isize == -1 {
            return;
        }
        // SAFETY: by this function's contract.
        unsafe { CloseHandle(handle) };
    }

    #[cfg(test)]
    type SetViewports = unsafe extern "system" fn(*mut c_void, u32, *const [f32; 6]);
    #[cfg(test)]
    type GetViewports = unsafe extern "system" fn(*mut c_void, *mut u32, *mut [f32; 6]);
    #[cfg(test)]
    type Draw = unsafe extern "system" fn(*mut c_void, u32, u32);

    /// `ID3D11DeviceContext::RSSetViewports` (slot 44) of one viewport.
    ///
    /// # Safety
    ///
    /// `context` is a live `ID3D11DeviceContext`, used inside the device's lock.
    #[cfg(test)]
    pub(super) unsafe fn set_viewport(context: *mut c_void, viewport: &[f32; 6]) {
        // SAFETY: by this function's contract; a `D3D11_VIEWPORT` is six floats.
        unsafe { slot::<SetViewports>(context, 44)(context, 1, viewport) };
    }

    /// `ID3D11DeviceContext::RSGetViewports` (slot 95): the first viewport, zero when none is set.
    ///
    /// # Safety
    ///
    /// As [`set_viewport`].
    #[cfg(test)]
    pub(super) unsafe fn viewport(context: *mut c_void) -> [f32; 6] {
        let mut count = 1u32;
        let mut viewport = [0f32; 6];
        // SAFETY: by this function's contract; room for one viewport is said.
        unsafe { slot::<GetViewports>(context, 95)(context, &mut count, &mut viewport) };
        viewport
    }

    /// `ID3D11DeviceContext::Draw` (slot 13) of no vertex: work on the immediate context that changes nothing.
    ///
    /// # Safety
    ///
    /// As [`set_viewport`].
    #[cfg(test)]
    pub(super) unsafe fn draw_nothing(context: *mut c_void) {
        // SAFETY: by this function's contract.
        unsafe { slot::<Draw>(context, 13)(context, 0, 0) };
    }

    /// The device's adapter's LUID, as [`cibucan_media::surface::luid`] writes it: `IDXGIDevice::GetAdapter`
    /// (slot 7), then `IDXGIAdapter::GetDesc` (slot 8).
    ///
    /// # Safety
    ///
    /// As [`set_protected`].
    pub(super) unsafe fn luid(device: *mut c_void) -> Option<alloc::string::String> {
        // SAFETY: as `set_protected`; each interface found is released once.
        unsafe {
            let dxgi = query(device, &IID_IDXGI_DEVICE);
            if dxgi.is_null() {
                return None;
            }
            let mut adapter = core::ptr::null_mut();
            let got = slot::<GetAdapter>(dxgi, 7)(dxgi, &mut adapter);
            release(dxgi);
            if got < 0 || adapter.is_null() {
                return None;
            }
            let mut desc: AdapterDesc = core::mem::zeroed();
            let described = slot::<GetDesc>(adapter, 8)(adapter, &mut desc);
            release(adapter);
            (described >= 0).then(|| cibucan_media::surface::luid(desc.luid_high, desc.luid_low))
        }
    }
}

/// Elsewhere there is no Direct3D: a D3D11 device never opens.
#[cfg(not(windows))]
mod d3d11 {
    use core::ffi::c_void;

    pub(super) unsafe fn set_protected(_device: *mut c_void) {}

    pub(super) unsafe fn multithread(_device: *mut c_void) -> *mut c_void {
        core::ptr::null_mut()
    }

    pub(super) unsafe fn enter(_multithread: *mut c_void) {}

    pub(super) unsafe fn leave(_multithread: *mut c_void) {}

    pub(super) unsafe fn close_handle(_handle: *mut c_void) {}

    #[cfg(test)]
    pub(super) unsafe fn set_viewport(_context: *mut c_void, _viewport: &[f32; 6]) {}

    #[cfg(test)]
    pub(super) unsafe fn viewport(_context: *mut c_void) -> [f32; 6] {
        [0.0; 6]
    }

    #[cfg(test)]
    pub(super) unsafe fn draw_nothing(_context: *mut c_void) {}

    #[cfg(test)]
    pub(super) unsafe fn is_protected(_device: *mut c_void) -> bool {
        false
    }

    pub(super) unsafe fn luid(_device: *mut c_void) -> Option<alloc::string::String> {
        None
    }
}

/// What a picture on a device says of its surfaces: their size (padded beyond what is shown), how many the pool
/// holds beyond what the decoder needs, the device by name, who may read them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SurfaceFacts {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) spare: u32,
    pub(crate) device: Option<alloc::string::String>,
    pub(crate) readers: Vec<&'static str>,
}

/// The facts of `frame`'s surfaces; `None` for a picture in memory.
pub(crate) fn surface_facts(frame: &frame::Video, spare: u32) -> Option<SurfaceFacts> {
    use cibucan_media::surface::reader;
    // SAFETY: the frame is alive for the borrow; its pool and the pool's device are read, and for D3D11 their
    // contexts are FFmpeg's D3D11 ones.
    unsafe {
        let frames = (*frame.as_ptr()).hw_frames_ctx;
        if frames.is_null() {
            return None;
        }
        let pool = (*frames).data.cast::<ffi::AVHWFramesContext>();
        let mut facts = SurfaceFacts {
            width: u32::try_from((*pool).width).unwrap_or(0),
            height: u32::try_from((*pool).height).unwrap_or(0),
            spare,
            ..SurfaceFacts::default()
        };
        if (*pool).format == ffi::AVPixelFormat::AV_PIX_FMT_D3D11 {
            let device = d3d11_device_of((*pool).device_ctx);
            if !device.is_null() {
                facts.device = d3d11::luid(device);
            }
            let hwctx = (*pool).hwctx.cast::<D3d11Frames>();
            let shader = !hwctx.is_null() && (*hwctx).bind_flags & BIND_SHADER_RESOURCE != 0;
            facts.readers = if shader {
                alloc::vec![reader::SHADER, reader::VIDEO_PROCESSOR]
            } else {
                alloc::vec![reader::VIDEO_PROCESSOR]
            };
        }
        Some(facts)
    }
}

/// # Safety
///
/// As [`pick_surface`]: makes the decoder's pool of D3D11 textures itself, bound for shaders as well, with its
/// `extra` surfaces; answers whether it did (else the libraries make their own when the format is answered).
unsafe fn pool_for_shaders(context: *mut ffi::AVCodecContext, format: ffi::AVPixelFormat) -> bool {
    // SAFETY: by this function's contract the context is a decoder being opened on a device.
    unsafe {
        if format != ffi::AVPixelFormat::AV_PIX_FMT_D3D11 {
            return false;
        }
        // Asked again when the stream's size changes: the pool of the old size goes.
        ffi::av_buffer_unref(&mut (*context).hw_frames_ctx);
        for bind in [BIND_SHADER_RESOURCE, 0] {
            let mut frames = core::ptr::null_mut();
            if ffi::avcodec_get_hw_frames_parameters(
                context,
                (*context).hw_device_ctx,
                format,
                &mut frames,
            ) < 0
            {
                return false;
            }
            let pool = (*frames).data.cast::<ffi::AVHWFramesContext>();
            (*pool).initial_pool_size += (*context).extra_hw_frames.max(0);
            let hwctx = (*pool).hwctx.cast::<D3d11Frames>();
            if !hwctx.is_null() {
                (*hwctx).bind_flags |= bind;
            }
            if ffi::av_hwframe_ctx_init(frames) >= 0 {
                (*context).hw_frames_ctx = frames;
                return true;
            }
            ffi::av_buffer_unref(&mut frames);
        }
        false
    }
}

/// # Safety
///
/// Called by the libraries with a decoder whose `opaque` holds the surface format wanted, and a list of formats
/// ending in `NONE`.
unsafe extern "C" fn pick_surface(
    context: *mut ffi::AVCodecContext,
    offered: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    // SAFETY: by this function's contract.
    unsafe {
        let wanted = (*context).opaque as isize as c_int;
        let mut at = offered;
        let mut first_in_memory = ffi::AVPixelFormat::AV_PIX_FMT_NONE;
        while *at != ffi::AVPixelFormat::AV_PIX_FMT_NONE {
            if *at as c_int == wanted {
                pool_for_shaders(context, *at);
                return *at;
            }
            let described = ffi::av_pix_fmt_desc_get(*at);
            if first_in_memory == ffi::AVPixelFormat::AV_PIX_FMT_NONE
                && !described.is_null()
                && (*described).flags & ffi::AV_PIX_FMT_FLAG_HWACCEL as u64 == 0
            {
                first_in_memory = *at;
            }
            at = at.add(1);
        }
        // The device cannot take this stream: decode in memory, part way, rather than fail.
        first_in_memory
    }
}

/// Tells a decoder to decode on `device` to `surface`, keeping `extra` more surfaces than it needs itself, for the
/// pictures held downstream. Before it is opened.
pub(crate) fn decode_on(
    decoder: &mut ffmpeg::decoder::Decoder,
    device: &Device,
    surface: format::Pixel,
    extra: u32,
) {
    // SAFETY: the decoder's context is ours and not open yet; it takes a reference of the device, and the format
    // wanted is kept in its `opaque`, which the bindings do not use.
    unsafe {
        let context = decoder.as_mut_ptr();
        (*context).hw_device_ctx = ffi::av_buffer_ref(device.context);
        (*context).opaque = ffi::AVPixelFormat::from(surface) as c_int as isize as *mut c_void;
        (*context).get_format = Some(pick_surface);
        (*context).extra_hw_frames = c_int::try_from(extra).unwrap_or(8);
    }
}

/// Tells an encoder of pictures from memory which device to encode them on. Before it is opened.
pub(crate) fn encode_on(encoder: &mut ffmpeg::encoder::video::Video, device: &Device) {
    // SAFETY: the encoder's context is ours and not open yet; it takes a reference of its own to the device, which
    // it gives up when it is closed.
    unsafe {
        (*encoder.as_mut_ptr()).hw_device_ctx = ffi::av_buffer_ref(device.context);
    }
}

/// Tells an encoder its pictures come as `like`'s surfaces: the same pool and device. Before it is opened.
pub(crate) fn encode_from_surfaces(
    encoder: &mut ffmpeg::encoder::video::Video,
    like: &frame::Video,
) {
    // SAFETY: the encoder's context is ours and not open yet; it takes references of the frame's pool of surfaces
    // and of its device.
    unsafe {
        let context = encoder.as_mut_ptr();
        let frames = (*like.as_ptr()).hw_frames_ctx;
        if frames.is_null() {
            return;
        }
        (*context).hw_frames_ctx = ffi::av_buffer_ref(frames);
        let pool = (*frames).data.cast::<ffi::AVHWFramesContext>();
        (*context).hw_device_ctx = ffi::av_buffer_ref((*pool).device_ref);
        (*context).pix_fmt = (*pool).format;
        (*context).sw_pix_fmt = (*pool).sw_format;
    }
}

/// A picture on a device, copied to memory: the one copy a chain that leaves the device makes.
pub(crate) fn download(surface: &frame::Video) -> Result<frame::Video, ffmpeg::Error> {
    let mut memory = frame::Video::empty();
    // SAFETY: both frames are ours; the transfer allocates the memory frame's planes.
    let done = unsafe { ffi::av_hwframe_transfer_data(memory.as_mut_ptr(), surface.as_ptr(), 0) };
    if done < 0 {
        return Err(ffmpeg::Error::from(done));
    }
    // SAFETY: as above; the times and flags are copied.
    let copied = unsafe { ffi::av_frame_copy_props(memory.as_mut_ptr(), surface.as_ptr()) };
    if copied < 0 {
        return Err(ffmpeg::Error::from(copied));
    }
    make_plain(&mut memory);
    Ok(memory)
}

/// Parameters describing a stream: its codec, its size or its sound, and the setup its decoder is given.
pub(crate) fn parameters_of(
    id: codec::Id,
    picture: Option<(u32, u32)>,
    sound: Option<(u32, u32)>,
    setup: &[u8],
) -> Result<codec::Parameters, String> {
    let mut parameters = codec::Parameters::new();
    // SAFETY: the parameters are ours alone; plain fields are written, and the layout by the libraries.
    unsafe {
        let raw = parameters.as_mut_ptr();
        (*raw).codec_id = id.into();
        // Neither pictures nor sound (subtitles): the codec says what it is.
        (*raw).codec_type = ffi::avcodec_get_type((*raw).codec_id);
        if let Some((width, height)) = picture {
            (*raw).codec_type = ffi::AVMediaType::AVMEDIA_TYPE_VIDEO;
            (*raw).width = c_int::try_from(width).unwrap_or(0);
            (*raw).height = c_int::try_from(height).unwrap_or(0);
        }
        if let Some((rate, channels)) = sound {
            (*raw).codec_type = ffi::AVMediaType::AVMEDIA_TYPE_AUDIO;
            (*raw).sample_rate = c_int::try_from(rate).unwrap_or(0);
            ffi::av_channel_layout_default(
                &mut (*raw).ch_layout,
                c_int::try_from(channels).unwrap_or(2),
            );
        }
    }
    if !setup.is_empty() {
        describe(&mut parameters, setup)?;
    }
    Ok(parameters)
}

/// The setup bytes parameters carry (FFmpeg's extradata).
pub(crate) fn setup_of(parameters: &codec::Parameters) -> Vec<u8> {
    // SAFETY: the parameters are alive for the borrow; `extradata_size` bytes are read.
    unsafe {
        let raw = parameters.as_ptr();
        if (*raw).extradata.is_null() || (*raw).extradata_size <= 0 {
            return Vec::new();
        }
        core::slice::from_raw_parts((*raw).extradata, (*raw).extradata_size as usize).to_vec()
    }
}

/// What parameters say of a stream: its size, its sound's rate and channels, and its bit rate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Shape {
    pub width: u32,
    pub height: u32,
    pub rate: u32,
    pub channels: u32,
    pub bit_rate: u64,
}

/// The shape parameters describe.
pub(crate) fn shape_of(parameters: &codec::Parameters) -> Shape {
    // SAFETY: the parameters are alive for the borrow; plain fields are read.
    unsafe {
        let raw = parameters.as_ptr();
        Shape {
            width: u32::try_from((*raw).width).unwrap_or(0),
            height: u32::try_from((*raw).height).unwrap_or(0),
            rate: u32::try_from((*raw).sample_rate).unwrap_or(0),
            channels: u32::try_from((*raw).ch_layout.nb_channels).unwrap_or(0),
            bit_rate: u64::try_from((*raw).bit_rate).unwrap_or(0),
        }
    }
}

/// The format in memory of a picture's surfaces: what it becomes when copied off the device.
pub(crate) fn surface_layout(frame: &frame::Video) -> Option<format::Pixel> {
    // SAFETY: the frame is alive for the borrow; its pool of surfaces is read when it has one.
    unsafe {
        let frames = (*frame.as_ptr()).hw_frames_ctx;
        if frames.is_null() {
            return None;
        }
        let pool = (*frames).data.cast::<ffi::AVHWFramesContext>();
        Some(format::Pixel::from((*pool).sw_format))
    }
}

/// Ends `output`. A muxer may answer how much it wrote last, which the bindings take for an error.
pub(crate) fn write_trailer(output: &mut format::context::Output) -> Result<(), ffmpeg::Error> {
    // SAFETY: the context is ours and begun; the libraries end it once.
    let made = unsafe { ffi::av_write_trailer(output.as_mut_ptr()) };
    if made < 0 {
        Err(ffmpeg::Error::from(made))
    } else {
        Ok(())
    }
}

/// Drops the first `count` bytes of `packet`'s data, without a copy: the reference stays on the same buffer.
pub(crate) fn skip_front(packet: &mut ffmpeg::Packet, count: usize) -> bool {
    let Ok(count) = c_int::try_from(count) else {
        return false;
    };
    // SAFETY: the packet is ours; its data stays inside the buffer it references, which is not changed.
    unsafe {
        let raw = packet.as_mut_ptr();
        if (*raw).data.is_null() || (*raw).size < count {
            return false;
        }
        (*raw).data = (*raw).data.add(count as usize);
        (*raw).size -= count;
    }
    true
}

/// How many samples of sound come before what is heard, to prime the decoder, as the container says it; 0 when it says
/// none. Their times are before the first sound heard.
pub(crate) fn priming_of(parameters: &codec::Parameters) -> i64 {
    // SAFETY: the parameters are alive for the borrow; a plain field is read.
    i64::from(unsafe { (*parameters.as_ptr()).initial_padding }).max(0)
}

/// Samples a frame of sound of `parameters` holds; 0 where they do not say.
pub(crate) fn frame_samples_of(parameters: &codec::Parameters) -> i64 {
    // SAFETY: the parameters are alive for the borrow; a plain field is read.
    i64::from(unsafe { (*parameters.as_ptr()).frame_size }).max(0)
}

/// The profile parameters name, as the libraries number it.
pub(crate) fn profile_of(parameters: &codec::Parameters) -> i32 {
    // SAFETY: the parameters are alive for the borrow; a plain field is read.
    unsafe { (*parameters.as_ptr()).profile }
}

/// Whether the filters are told the range of their pictures when they are made: from FFmpeg 7 on. Before, they go by
/// each picture's own.
pub(crate) fn filters_are_told_the_range() -> bool {
    // SAFETY: a number of the library's own.
    unsafe { ffi::avfilter_version() >> 16 >= 10 }
}

/// Tells an encoder not yet open the colour `frame` states and the `range` it is given its pictures in, so its stream
/// says the same of itself.
pub(crate) fn encode_colour(
    encoder: &mut ffmpeg::encoder::video::Video,
    frame: &frame::Video,
    range: ffmpeg::color::Range,
) {
    // SAFETY: the encoder's context is ours and not open yet; the frame is alive for the borrow; plain fields.
    unsafe {
        let context = encoder.as_mut_ptr();
        let frame = frame.as_ptr();
        (*context).colorspace = (*frame).colorspace;
        (*context).color_range = range.into();
        (*context).color_primaries = (*frame).color_primaries;
        (*context).color_trc = (*frame).color_trc;
    }
}

/// What `parameters` say of their pictures' colour, unspecified as the libraries say it.
pub(crate) fn parameters_colour(
    parameters: &codec::Parameters,
) -> (
    ffmpeg::color::Space,
    ffmpeg::color::Range,
    ffmpeg::color::Primaries,
    ffmpeg::color::TransferCharacteristic,
) {
    // SAFETY: the parameters are alive for the borrow; plain fields are read.
    unsafe {
        let raw = parameters.as_ptr();
        (
            (*raw).color_space.into(),
            (*raw).color_range.into(),
            (*raw).color_primaries.into(),
            (*raw).color_trc.into(),
        )
    }
}

/// The codec the libraries call `name`, whether or not this build decodes it. A decoder may go by another name than its
/// codec: `dts` is decoded by `dca`, and `av1` may be by `libdav1d` alone.
pub(crate) fn codec_named(name: &str) -> Option<codec::Id> {
    let name = alloc::ffi::CString::new(name).ok()?;
    // SAFETY: a lookup in the libraries' static table of codecs by a string ended by a NUL; null for an unknown name.
    unsafe {
        let described = ffi::avcodec_descriptor_get_by_name(name.as_ptr());
        (!described.is_null()).then(|| (*described).id.into())
    }
}

/// Whether every packet of codec `id` stands alone: the libraries mark it as coded each by itself (PCM, a
/// picture codec of still pictures).
pub(crate) fn intra_only(id: codec::Id) -> bool {
    // SAFETY: a lookup in the libraries' static table of codecs; null for an id it does not know.
    unsafe {
        let described = ffi::avcodec_descriptor_get(id.into());
        !described.is_null() && (*described).props & ffi::AV_CODEC_PROP_INTRA_ONLY as c_int != 0
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Where each channel of sound is heard: a layout of the libraries' and the speakers a flow names, both ways.

/// The speakers of `layout` by the libraries' names for them (`FL`, `FR`, `FC`, `LFE`, `SL`, …, which are the
/// names a flow uses); `None` when its order is not stated or a channel is no speaker.
///
/// # Safety
///
/// `layout` is a live, initialised layout.
unsafe fn speakers_in(layout: *const ffi::AVChannelLayout) -> Option<Vec<alloc::string::String>> {
    // SAFETY: by this function's contract; a name is written into a buffer of ours, ended by a NUL.
    unsafe {
        if (*layout).order == ffi::AVChannelOrder::AV_CHANNEL_ORDER_UNSPEC
            || (*layout).order == ffi::AVChannelOrder::AV_CHANNEL_ORDER_AMBISONIC
        {
            return None;
        }
        let count = u32::try_from((*layout).nb_channels).ok()?;
        let mut speakers = Vec::with_capacity(count as usize);
        for at in 0..count {
            let channel = ffi::av_channel_layout_channel_from_index(layout, at);
            // Below 0: none; from `AV_CHAN_UNUSED` on: no speaker.
            if (channel as c_int) < 0
                || (channel as c_int) >= ffi::AVChannel::AV_CHAN_UNUSED as c_int
            {
                return None;
            }
            let mut name = [0 as core::ffi::c_char; 32];
            if ffi::av_channel_name(name.as_mut_ptr(), name.len(), channel) < 0 {
                return None;
            }
            let text = core::ffi::CStr::from_ptr(name.as_ptr()).to_str().ok()?;
            speakers.push(text.into());
        }
        Some(speakers)
    }
}

/// The speakers of a frame of sound, as [`speakers_in`].
pub(crate) fn speakers_of(frame: &frame::Audio) -> Option<Vec<alloc::string::String>> {
    // SAFETY: the frame is alive for the borrow, and its layout with it.
    unsafe { speakers_in(&(*frame.as_ptr()).ch_layout) }
}

/// Fills `layout` with `speakers` when they make one of `channels` the libraries know, else the libraries' usual
/// layout of that many channels.
///
/// # Safety
///
/// `layout` is a live layout, which is uninitialised first.
unsafe fn fill_layout(
    layout: *mut ffi::AVChannelLayout,
    speakers: Option<&[alloc::string::String]>,
    channels: u32,
) {
    let named = speakers
        .filter(|speakers| speakers.len() == channels as usize)
        .and_then(|speakers| alloc::ffi::CString::new(speakers.join("+")).ok());
    // SAFETY: by this function's contract; a layout read from a NUL-ended name, else made from a count.
    unsafe {
        ffi::av_channel_layout_uninit(layout);
        if let Some(named) = named
            && ffi::av_channel_layout_from_string(layout, named.as_ptr()) >= 0
            && u32::try_from((*layout).nb_channels).ok() == Some(channels)
        {
            return;
        }
        ffi::av_channel_layout_uninit(layout);
        ffi::av_channel_layout_default(layout, c_int::try_from(channels).unwrap_or(2));
    }
}

/// The libraries' text for the layout of `speakers` (`FL+FR+FC+LFE+SL+SR`), else for their usual layout of
/// `channels` (`5.1`): what a graph of filters is told.
pub(crate) fn layout_text(
    speakers: Option<&[alloc::string::String]>,
    channels: u32,
) -> alloc::string::String {
    // SAFETY: a layout of our own, filled, described into a buffer of ours ended by a NUL, then freed.
    unsafe {
        let mut layout: ffi::AVChannelLayout = core::mem::zeroed();
        fill_layout(&mut layout, speakers, channels);
        let mut text = [0 as core::ffi::c_char; 256];
        let written = ffi::av_channel_layout_describe(&layout, text.as_mut_ptr(), text.len());
        ffi::av_channel_layout_uninit(&mut layout);
        if written < 0 {
            return alloc::format!("{channels}c");
        }
        core::ffi::CStr::from_ptr(text.as_ptr())
            .to_str()
            .map_or_else(
                |_| alloc::format!("{channels}c"),
                alloc::string::ToString::to_string,
            )
    }
}

/// Tells an encoder not yet open that its sound is laid out as `frame`'s.
pub(crate) fn encode_layout(
    encoder: &mut ffmpeg::encoder::audio::Audio,
    frame: &frame::Audio,
) -> bool {
    // SAFETY: the encoder's context is ours and not open yet; the copy replaces its layout.
    unsafe {
        ffi::av_channel_layout_copy(
            &mut (*encoder.as_mut_ptr()).ch_layout,
            &(*frame.as_ptr()).ch_layout,
        ) >= 0
    }
}

/// What a frame says of itself that its flow's description says too, as numbers to compare cheaply: a picture's
/// size, format, pool of surfaces, colour and pixel's shape; sound's rate, format and layout.
pub(crate) fn frame_key(frame: *const ffi::AVFrame, picture: bool) -> [i64; 9] {
    // SAFETY: the caller's frame is alive; plain fields are read.
    unsafe {
        if picture {
            let pool = (*frame).hw_frames_ctx;
            [
                i64::from((*frame).width),
                i64::from((*frame).height),
                i64::from((*frame).format),
                if pool.is_null() {
                    0
                } else {
                    (*pool).data as i64
                },
                (*frame).colorspace as i64,
                (*frame).color_range as i64,
                (*frame).color_primaries as i64,
                ((*frame).color_trc as i64) << 32 | i64::from((*frame).sample_aspect_ratio.num),
                i64::from((*frame).sample_aspect_ratio.den),
            ]
        } else {
            let layout = &(*frame).ch_layout;
            [
                i64::from((*frame).sample_rate),
                i64::from((*frame).format),
                i64::from(layout.nb_channels),
                layout.order as i64,
                if layout.order == ffi::AVChannelOrder::AV_CHANNEL_ORDER_NATIVE {
                    layout.u.mask as i64
                } else {
                    0
                },
                0,
                0,
                0,
                0,
            ]
        }
    }
}

/// [`frame_key`] of a picture.
pub(crate) fn picture_key(frame: &frame::Video) -> [i64; 9] {
    // SAFETY: the frame is alive for the borrow.
    frame_key(unsafe { frame.as_ptr() }, true)
}

/// [`frame_key`] of sound.
pub(crate) fn sound_key(frame: &frame::Audio) -> [i64; 9] {
    // SAFETY: as above.
    frame_key(unsafe { frame.as_ptr() }, false)
}

/// A ratio the libraries say as the shape of a pixel: `None` when it is not stated (0 in either part).
fn aspect_of(ratio: ffi::AVRational) -> Option<(u32, u32)> {
    let width = u32::try_from(ratio.num).ok().filter(|part| *part > 0)?;
    let height = u32::try_from(ratio.den).ok().filter(|part| *part > 0)?;
    let mut reduced = (0, 0);
    // SAFETY: plain arithmetic of the libraries' on numbers of ours.
    unsafe {
        ffi::av_reduce(
            &mut reduced.0,
            &mut reduced.1,
            i64::from(width),
            i64::from(height),
            i64::from(i32::MAX),
        );
    }
    Some((
        u32::try_from(reduced.0).ok()?,
        u32::try_from(reduced.1).ok()?,
    ))
}

fn ratio_of((width, height): (u32, u32)) -> ffi::AVRational {
    ffi::AVRational {
        num: c_int::try_from(width).unwrap_or(1),
        den: c_int::try_from(height).unwrap_or(1).max(1),
    }
}

/// Whether `frame` is two fields. The bindings read a field of its own for this with FFmpeg 7, which only the
/// libraries' decoders keep beside the flag.
pub(crate) fn is_interlaced(frame: &frame::Video) -> bool {
    // SAFETY: a plain read of the frame's field.
    unsafe { (*frame.as_ptr()).flags & ffi::AV_FRAME_FLAG_INTERLACED != 0 }
}

/// Whether `frame` is a key frame, by its flag as [`is_interlaced`].
pub(crate) fn is_key(frame: &frame::Video) -> bool {
    // SAFETY: a plain read of the frame's field.
    unsafe { (*frame.as_ptr()).flags & ffi::AV_FRAME_FLAG_KEY != 0 }
}

pub(crate) fn set_key(frame: &mut frame::Video, key: bool) {
    // SAFETY: the frame header is owned by the mutable borrow.
    unsafe {
        (*frame.as_mut_ptr()).flags &= !ffi::AV_FRAME_FLAG_KEY;
        (*frame.as_mut_ptr()).flags |= i32::from(key) * ffi::AV_FRAME_FLAG_KEY;
    }
}

pub(crate) fn set_quantizer(frame: &mut frame::Video, lambda: i32) {
    // SAFETY: the frame header is owned by the mutable borrow.
    unsafe { (*frame.as_mut_ptr()).quality = lambda };
}

/// Takes the next frame out of `sink`. The libraries move it into `frame` as it is, so what that held is given back
/// first: it would be lost.
pub(crate) fn next_frame(
    sink: &mut ffmpeg::filter::Sink<'_>,
    frame: &mut ffmpeg::Frame,
) -> Result<(), ffmpeg::Error> {
    // SAFETY: the frame is a valid one borrowed mutably; empty already, nothing is done.
    unsafe { ffi::av_frame_unref(frame.as_mut_ptr()) };
    sink.frame(frame)
}

/// The memory of a frame, held once more to see who else holds it.
#[cfg(test)]
pub(crate) struct Watched(*mut ffi::AVBufferRef);

#[cfg(test)]
impl Watched {
    /// The first piece of memory `frame` has, if it has any.
    pub(crate) fn of(frame: &ffmpeg::Frame) -> Option<Watched> {
        // SAFETY: the frame is a valid one, and only a piece it has is held.
        unsafe {
            let held = (*frame.as_ptr()).buf[0];
            (!held.is_null()).then(|| Watched(ffi::av_buffer_ref(held)))
        }
    }

    /// Whether nobody else holds it.
    pub(crate) fn is_let_go(&self) -> bool {
        // SAFETY: a hold of our own, given back when this is dropped.
        unsafe { ffi::av_buffer_get_ref_count(self.0) == 1 }
    }
}

#[cfg(test)]
impl Drop for Watched {
    fn drop(&mut self) {
        // SAFETY: as in `is_let_go`; nothing uses it after.
        unsafe { ffi::av_buffer_unref(&mut self.0) };
    }
}

/// Says `frame` is two fields, the top one first.
pub(crate) fn set_interlaced(frame: &mut frame::Video) {
    // SAFETY: a plain write of a field of the frame borrowed mutably.
    unsafe {
        (*frame.as_mut_ptr()).flags |=
            ffi::AV_FRAME_FLAG_INTERLACED | ffi::AV_FRAME_FLAG_TOP_FIELD_FIRST;
    }
}

/// Takes the captions a picture carries (ATSC A/53, three bytes a pair) off it.
pub(crate) fn take_captions(frame: &mut frame::Video) -> Option<Vec<u8>> {
    let kind = ffi::AVFrameSideDataType::AV_FRAME_DATA_A53_CC;
    // SAFETY: the frame is borrowed mutably; its side data is read, `size` bytes at `data`, before it is removed.
    unsafe {
        let found = ffi::av_frame_get_side_data(frame.as_ptr(), kind);
        if found.is_null() || (*found).data.is_null() {
            return None;
        }
        let captions = core::slice::from_raw_parts((*found).data, (*found).size).to_vec();
        ffi::av_frame_remove_side_data(frame.as_mut_ptr(), kind);
        Some(captions)
    }
}

/// Has a picture that carries no captions carry these.
pub(crate) fn give_captions(frame: &mut frame::Video, captions: &[u8]) {
    let kind = ffi::AVFrameSideDataType::AV_FRAME_DATA_A53_CC;
    // SAFETY: the frame is borrowed mutably; what the libraries give is `captions.len()` bytes of its own.
    unsafe {
        let made = ffi::av_frame_new_side_data(frame.as_mut_ptr(), kind, captions.len());
        if !made.is_null() {
            core::ptr::copy_nonoverlapping(captions.as_ptr(), (*made).data, captions.len());
        }
    }
}

/// Says how long a picture is shown, in ticks of its time base.
pub(crate) fn set_frame_lasts(frame: &mut frame::Video, lasts: i64) {
    // SAFETY: a plain write of a field of the frame borrowed mutably.
    unsafe { (*frame.as_mut_ptr()).duration = lasts };
}

/// The shape of a pixel a picture says.
pub(crate) fn frame_pixel_aspect(frame: &frame::Video) -> Option<(u32, u32)> {
    // SAFETY: a plain read of the frame's field.
    aspect_of(unsafe { (*frame.as_ptr()).sample_aspect_ratio })
}

/// Says the shape of `frame`'s pixels.
pub(crate) fn set_frame_pixel_aspect(frame: &mut frame::Video, aspect: (u32, u32)) {
    // SAFETY: a plain write of a field of the frame borrowed mutably.
    unsafe { (*frame.as_mut_ptr()).sample_aspect_ratio = ratio_of(aspect) };
}

/// The shape of a pixel a track of a container says: the container's word first, else the stream's.
pub(crate) fn stream_pixel_aspect(stream: &format::stream::Stream<'_>) -> Option<(u32, u32)> {
    // SAFETY: the stream and its parameters are alive for the borrow; plain fields are read.
    unsafe {
        aspect_of((*stream.as_ptr()).sample_aspect_ratio)
            .or_else(|| aspect_of((*stream.parameters().as_ptr()).sample_aspect_ratio))
    }
}

/// Says the shape of a pixel in a track's parameters, as a container writes it.
pub(crate) fn set_parameters_pixel_aspect(parameters: &mut codec::Parameters, aspect: (u32, u32)) {
    // SAFETY: the parameters are borrowed mutably; a plain field is written.
    unsafe { (*parameters.as_mut_ptr()).sample_aspect_ratio = ratio_of(aspect) };
}

/// Says the shape of a pixel of a track being written, where the containers that read it from the stream look.
pub(crate) fn set_stream_pixel_aspect(
    stream: &mut format::stream::StreamMut<'_>,
    aspect: (u32, u32),
) {
    // SAFETY: the stream is borrowed mutably from its output; a plain field is written.
    unsafe { (*stream.as_mut_ptr()).sample_aspect_ratio = ratio_of(aspect) };
}

/// Degrees clockwise whoever shows a picture turns it, to the nearest quarter turn, from a display matrix of nine
/// numbers.
///
/// # Safety
///
/// `matrix` points to nine readable `i32`.
unsafe fn turn_of(matrix: *const i32) -> u32 {
    // SAFETY: the caller's matrix is nine numbers; the libraries read them.
    let counterclockwise = unsafe { ffi::av_display_rotation_get(matrix) };
    if !counterclockwise.is_finite() {
        return 0;
    }
    #[allow(clippy::cast_possible_truncation)]
    let quarters = (-counterclockwise / 90.0).round() as i64;
    u32::try_from(quarters.rem_euclid(4) * 90).unwrap_or(0)
}

/// How far a track of a container says its pictures are to be turned clockwise when shown, when it says.
pub(crate) fn stream_rotation(stream: &format::stream::Stream<'_>) -> Option<u32> {
    // SAFETY: the stream's parameters are alive for the borrow; the libraries look up their side data, whose size
    // is checked before its nine numbers are read.
    unsafe {
        let parameters = stream.parameters();
        let raw = parameters.as_ptr();
        let found = ffi::av_packet_side_data_get(
            (*raw).coded_side_data,
            (*raw).nb_coded_side_data,
            ffi::AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX,
        );
        if found.is_null()
            || (*found).size < 9 * core::mem::size_of::<i32>()
            || (*found).data.is_null()
        {
            return None;
        }
        Some(turn_of((*found).data.cast::<i32>()))
    }
}

/// Says in a track's parameters that its pictures are to be turned `turn` degrees clockwise when shown, as the
/// containers write it; nothing for 0.
pub(crate) fn set_parameters_rotation(parameters: &mut codec::Parameters, turn: u32) {
    if turn.is_multiple_of(360) {
        return;
    }
    // SAFETY: the parameters are borrowed mutably; the libraries add side data of nine numbers to them, written
    // by the libraries.
    unsafe {
        let raw = parameters.as_mut_ptr();
        let made = ffi::av_packet_side_data_new(
            &mut (*raw).coded_side_data,
            &mut (*raw).nb_coded_side_data,
            ffi::AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX,
            9 * core::mem::size_of::<i32>(),
            0,
        );
        if !made.is_null() {
            // The matrix turns clockwise by what it is set to; `ffmpeg` reads back the turn to make (`-get`).
            ffi::av_display_rotation_set((*made).data.cast::<i32>(), f64::from(turn));
        }
    }
}

/// A test's picture that says it is on a device of `format` (a pool of no device, which nothing reads), whose
/// `data[0]` and `data[3]` are the given pointers: what a unit makes of a device's frame, without the device.
#[cfg(test)]
pub(crate) fn device_frame_for_test(
    format: format::Pixel,
    first: *mut u8,
    fourth: *mut u8,
) -> Option<frame::Video> {
    let mut frame = frame::Video::empty();
    // SAFETY: the frame is new and ours; its pool is a plain buffer of the libraries', unreferenced with the frame,
    // and its planes are never read by the unit that holds it.
    unsafe {
        let raw = frame.as_mut_ptr();
        (*raw).format = ffi::AVPixelFormat::from(format) as c_int;
        (*raw).width = 64;
        (*raw).height = 64;
        (*raw).hw_frames_ctx = ffi::av_buffer_allocz(16);
        if (*raw).hw_frames_ctx.is_null() {
            return None;
        }
        (*raw).data[0] = first;
        (*raw).data[3] = fourth;
    }
    Some(frame)
}
