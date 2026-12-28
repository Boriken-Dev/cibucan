//! The libraries' subtitle decoders and encoders, for which the bindings
//! have no safe word, and the palette pictures written as PNG. Each
//! function here is safe to call: it takes and gives owned memory.

use alloc::ffi::CString;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::{CStr, c_char, c_int};

use ffmpeg_next as ffmpeg;

use ffmpeg::codec::packet::Mut as _;
use ffmpeg::ffi;

use super::PADDING;

/// The most a side of a canvas or a picture may be.
pub(crate) const SIDE: u32 = 8192;
/// The most pictures one packet may give.
const RECTS: u32 = 64;
/// The most bytes of one event's words that are read.
const WORDS: usize = 64 * 1024;

/// A picture of up to 256 colours.
#[derive(Debug, Clone, Default)]
pub(crate) struct Bitmap {
    /// Its left edge.
    pub x: i32,
    /// Its top edge.
    pub y: i32,
    /// Its width, at most [`SIDE`].
    pub width: u32,
    /// Its height, at most [`SIDE`].
    pub height: u32,
    /// Shown also when no subtitles were asked for.
    pub forced: bool,
    /// `0xAARRGGBB`, 256 at most.
    pub colours: Vec<u32>,
    /// A colour a pixel, row after row, `width` to a row.
    pub indices: Vec<u8>,
}

/// One thing a packet says to show.
#[derive(Debug, Clone)]
pub(crate) enum Rect {
    /// A picture.
    Picture(Bitmap),
    /// An event of ASS: `ReadOrder,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text`.
    Event(String),
}

/// What a packet was read into.
#[derive(Debug)]
pub(crate) struct Decoded {
    /// How long after the packet's time it begins to show, in milliseconds.
    pub begins_ms: u32,
    /// How long after the packet's time it ends; `None` when nothing says.
    pub ends_ms: Option<u32>,
    /// What shows; empty clears.
    pub rects: Vec<Rect>,
}

/// What a decoder made of a packet.
#[derive(Debug)]
pub(crate) enum Read {
    /// It keeps the packet: the event goes on in the next.
    Waiting,
    /// The packet was read and says nothing.
    Nothing,
    /// An event.
    Shows(Decoded),
}

/// The decoder of `codec`, by the codec's name or the decoder's; null when the build has none.
fn decoder_of(codec: &str) -> *const ffi::AVCodec {
    let Ok(name) = CString::new(codec) else {
        return core::ptr::null();
    };
    // SAFETY: lookups in the libraries' static tables by a string ended by a NUL; null for an unknown name.
    unsafe {
        let described = ffi::avcodec_descriptor_get_by_name(name.as_ptr());
        if described.is_null() {
            ffi::avcodec_find_decoder_by_name(name.as_ptr())
        } else {
            ffi::avcodec_find_decoder((*described).id)
        }
    }
}

/// Whether the build decodes `codec`.
pub(crate) fn decodes(codec: &str) -> bool {
    !decoder_of(codec).is_null()
}

/// Whether the build writes PNG.
pub(crate) fn writes_png() -> bool {
    // SAFETY: a lookup in the libraries' static table.
    unsafe { !ffi::avcodec_find_encoder(ffi::AVCodecID::AV_CODEC_ID_PNG).is_null() }
}

/// A codec context of our own, freed with all it holds.
struct Context(*mut ffi::AVCodecContext);

impl Context {
    fn of(codec: *const ffi::AVCodec) -> Result<Context, String> {
        if codec.is_null() {
            return Err("the FFmpeg build has no such codec".into());
        }
        // SAFETY: a codec of the libraries' table.
        let context = unsafe { ffi::avcodec_alloc_context3(codec) };
        if context.is_null() {
            return Err("no memory for a codec".into());
        }
        Ok(Context(context))
    }

    fn open(&mut self) -> Result<(), String> {
        // SAFETY: a context made for its codec, not yet open.
        let opened =
            unsafe { ffi::avcodec_open2(self.0, core::ptr::null(), core::ptr::null_mut()) };
        if opened < 0 {
            return Err(format!(
                "a codec did not open: {}",
                ffmpeg::Error::from(opened)
            ));
        }
        Ok(())
    }

    fn extradata(&self) -> Vec<u8> {
        // SAFETY: the context's extradata is null or `extradata_size` bytes.
        unsafe { copied((*self.0).extradata, (*self.0).extradata_size) }
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: ours alone; it frees its extradata and subtitle header too.
        unsafe { ffi::avcodec_free_context(&mut self.0) }
    }
}

/// `size` bytes at `from`, copied.
///
/// # Safety
///
/// `from` is null or holds `size` bytes.
unsafe fn copied(from: *const u8, size: c_int) -> Vec<u8> {
    match usize::try_from(size) {
        // SAFETY: the caller's word.
        Ok(size) if !from.is_null() && size > 0 => unsafe {
            core::slice::from_raw_parts(from, size).to_vec()
        },
        _ => Vec::new(),
    }
}

/// `bytes` in memory of the libraries' own allocator, zeros after them; null when there is none.
fn allocated(bytes: &[u8]) -> *mut u8 {
    // SAFETY: a zeroed block larger than what is copied into it.
    unsafe {
        let held = ffi::av_mallocz(bytes.len() + PADDING).cast::<u8>();
        if !held.is_null() {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), held, bytes.len());
        }
        held
    }
}

/// A subtitle of the libraries, freed with its rectangles.
struct Held(ffi::AVSubtitle);

impl Held {
    fn new() -> Held {
        // SAFETY: a plain structure of the libraries' whose empty value is all zeros.
        Held(unsafe { core::mem::zeroed() })
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: it holds what the libraries allocated, or nothing; freeing leaves it empty.
        unsafe { ffi::avsubtitle_free(&mut self.0) }
    }
}

/// A subtitle decoder, open.
pub(crate) struct Decoder {
    context: Context,
}

// SAFETY: the context is reached only through this value.
unsafe impl Send for Decoder {}

impl core::fmt::Debug for Decoder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Decoder").finish_non_exhaustive()
    }
}

impl Decoder {
    /// Opens the decoder of `codec` over `setup`, for packets placed in `num / den` seconds. A `strict` one says a
    /// packet it cannot read whole is a failure rather than give a part.
    pub(crate) fn open(
        codec: &str,
        setup: &[u8],
        (num, den): (u32, u32),
        strict: bool,
    ) -> Result<Decoder, String> {
        let context = Context::of(decoder_of(codec))?;
        let mut made = Decoder { context };
        let size = c_int::try_from(setup.len()).map_err(|_| "a setup too long")?;
        let (num, den) = (
            c_int::try_from(num).map_err(|_| "a time base out of range")?,
            c_int::try_from(den).map_err(|_| "a time base out of range")?,
        );
        let context = made.context.0;
        // SAFETY: a context of our own, not yet open; the extradata is the libraries' own memory, freed with it.
        unsafe {
            if size > 0 {
                let held = allocated(setup);
                if held.is_null() {
                    return Err("no memory for a codec's setup".into());
                }
                (*context).extradata = held;
                (*context).extradata_size = size;
            }
            (*context).pkt_timebase = ffi::AVRational { num, den };
            (*context).max_pixels = i64::from(SIDE) * i64::from(SIDE);
            if strict {
                (*context).err_recognition |= ffi::AV_EF_EXPLODE;
            }
        }
        made.context.open()?;
        Ok(made)
    }

    /// The ASS header a decoder of text wrote: its styles.
    pub(crate) fn header(&self) -> Vec<u8> {
        let context = self.context.0;
        // SAFETY: the open context's header is null or `subtitle_header_size` bytes.
        unsafe { copied((*context).subtitle_header, (*context).subtitle_header_size) }
    }

    /// The canvas the decoder knows of, `(0, 0)` where it knows none.
    pub(crate) fn canvas(&self) -> (u32, u32) {
        // SAFETY: the open context, ours.
        let (width, height) = unsafe { ((*self.context.0).width, (*self.context.0).height) };
        (
            u32::try_from(width).unwrap_or(0),
            u32::try_from(height).unwrap_or(0),
        )
    }

    /// Reads one packet, shown at `pts` for `length` (0 unknown).
    ///
    /// # Errors
    ///
    /// Why the packet was not read; the decoder goes on with the next.
    pub(crate) fn decode(&mut self, data: &[u8], pts: i64, length: i64) -> Result<Read, String> {
        let mut packet = ffmpeg::Packet::copy(data);
        packet.set_pts(Some(pts));
        packet.set_dts(Some(pts));
        packet.set_duration(length);
        let mut held = Held::new();
        let mut got: c_int = 0;
        // SAFETY: an open decoder of subtitles, an empty subtitle of ours and a packet of ours, padded.
        let read = unsafe {
            ffi::avcodec_decode_subtitle2(
                self.context.0,
                &mut held.0,
                &mut got,
                packet.as_mut_ptr(),
            )
        };
        if read < 0 {
            return Err(format!(
                "a subtitle was not read: {}",
                ffmpeg::Error::from(read)
            ));
        }
        if got == 0 {
            // Of a packet it keeps, none of the bytes is said to be read.
            return Ok(if read == 0 {
                Read::Waiting
            } else {
                Read::Nothing
            });
        }
        let subtitle = &held.0;
        if subtitle.num_rects > RECTS {
            return Err(format!("a subtitle of {} parts", subtitle.num_rects));
        }
        let mut rects = Vec::new();
        let mut area = 0u64;
        for at in 0..subtitle.num_rects as usize {
            // SAFETY: `rects` holds `num_rects` rectangles, alive until the subtitle is freed.
            let rect = unsafe { &**subtitle.rects.add(at) };
            // All the pictures together are held to one canvas of the largest size, before any is copied.
            let side = |of: c_int| u64::try_from(of).unwrap_or(0);
            area = area.saturating_add(side(rect.w).saturating_mul(side(rect.h)));
            if area > u64::from(SIDE) * u64::from(SIDE) {
                return Err("more pictures than a canvas holds".into());
            }
            // SAFETY: a rectangle the decoder filled.
            if let Some(rect) = unsafe { read_rect(rect) }? {
                rects.push(rect);
            }
        }
        let ends = subtitle.end_display_time;
        Ok(Read::Shows(Decoded {
            begins_ms: subtitle.start_display_time,
            ends_ms: (ends != u32::MAX && ends > subtitle.start_display_time).then_some(ends),
            rects,
        }))
    }
}

/// The words at `from`, the first [`WORDS`] of them.
///
/// # Safety
///
/// `from` is null or a string ended by a NUL.
unsafe fn words(from: *const c_char) -> String {
    if from.is_null() {
        return String::new();
    }
    // SAFETY: the caller's word.
    let bytes = unsafe { CStr::from_ptr(from) }.to_bytes();
    String::from_utf8_lossy(&bytes[..bytes.len().min(WORDS)]).into_owned()
}

/// A rectangle of a decoder's, copied; `None` for one that says nothing.
///
/// # Safety
///
/// The decoder filled `rect`: a bitmap's `data` holds `h` rows of `linesize` bytes and `nb_colors` colours.
unsafe fn read_rect(rect: &ffi::AVSubtitleRect) -> Result<Option<Rect>, String> {
    match rect.type_ {
        ffi::AVSubtitleType::SUBTITLE_ASS => {
            // SAFETY: an event is a string, the caller's word.
            Ok(Some(Rect::Event(unsafe { words(rect.ass) })))
        }
        ffi::AVSubtitleType::SUBTITLE_BITMAP => {
            let side = |of: c_int| u32::try_from(of).ok().filter(|of| (1..=SIDE).contains(of));
            let (Some(width), Some(height)) = (side(rect.w), side(rect.h)) else {
                return Err(format!("a picture of {} by {}", rect.w, rect.h));
            };
            let row = width as usize;
            let stride = usize::try_from(rect.linesize[0]).unwrap_or(0);
            let colours = usize::try_from(rect.nb_colors).unwrap_or(0);
            if rect.data[0].is_null() || rect.data[1].is_null() || stride < row {
                return Err("a picture with no pixels".into());
            }
            if !(1..=256).contains(&colours) {
                return Err(format!("a palette of {} colours", rect.nb_colors));
            }
            let mut indices = Vec::new();
            if indices.try_reserve_exact(row * height as usize).is_err() {
                return Err("no memory for a picture".into());
            }
            for y in 0..height as usize {
                // SAFETY: row `y` of `height`, `row` bytes of its `stride`.
                let line =
                    unsafe { core::slice::from_raw_parts(rect.data[0].add(y * stride), row) };
                indices.extend_from_slice(line);
            }
            let palette = rect.data[1].cast::<u32>();
            let colours = (0..colours)
                // SAFETY: the palette holds `nb_colors` words of 4 bytes, read wherever they lie.
                .map(|at| unsafe { palette.add(at).read_unaligned() })
                .collect();
            Ok(Some(Rect::Picture(Bitmap {
                x: rect.x,
                y: rect.y,
                width,
                height,
                forced: rect.flags & ffi::AV_SUBTITLE_FLAG_FORCED != 0,
                colours,
                indices,
            })))
        }
        _ => Ok(None),
    }
}

/// A frame of our own, freed with what it holds.
struct Frame(*mut ffi::AVFrame);

impl Drop for Frame {
    fn drop(&mut self) {
        // SAFETY: ours alone; freeing null does nothing.
        unsafe { ffi::av_frame_free(&mut self.0) }
    }
}

/// `bitmap` as a PNG image with a palette.
pub(crate) fn png(bitmap: &Bitmap) -> Result<Vec<u8>, String> {
    let (width, height) = (bitmap.width, bitmap.height);
    let sides = (1..=SIDE).contains(&width) && (1..=SIDE).contains(&height);
    if !sides || bitmap.indices.len() != width as usize * height as usize {
        return Err(format!("a picture of {width} by {height}"));
    }
    // SAFETY: a lookup in the libraries' static table.
    let mut context =
        Context::of(unsafe { ffi::avcodec_find_encoder(ffi::AVCodecID::AV_CODEC_ID_PNG) })?;
    // SAFETY: a context of our own, not yet open.
    unsafe {
        (*context.0).width = width as c_int;
        (*context.0).height = height as c_int;
        (*context.0).pix_fmt = ffi::AVPixelFormat::AV_PIX_FMT_PAL8;
        (*context.0).time_base = ffi::AVRational { num: 1, den: 1 };
        (*context.0).thread_count = 1;
    }
    context.open()?;
    // SAFETY: allocates a frame, or answers null.
    let frame = Frame(unsafe { ffi::av_frame_alloc() });
    if frame.0.is_null() {
        return Err("no memory for a picture".into());
    }
    // SAFETY: an empty frame of ours is given a size and a layout, then its buffers, which for `PAL8` are
    // `height` rows of `linesize[0]` and a palette of 256 words; only those are written.
    unsafe {
        (*frame.0).width = width as c_int;
        (*frame.0).height = height as c_int;
        (*frame.0).format = ffi::AVPixelFormat::AV_PIX_FMT_PAL8 as c_int;
        if ffi::av_frame_get_buffer(frame.0, 0) < 0 {
            return Err("no memory for a picture".into());
        }
        let stride = usize::try_from((*frame.0).linesize[0]).unwrap_or(0);
        let row = width as usize;
        if stride < row {
            return Err("a picture's rows are too short".into());
        }
        for (y, line) in bitmap.indices.chunks_exact(row).enumerate() {
            core::ptr::copy_nonoverlapping(line.as_ptr(), (*frame.0).data[0].add(y * stride), row);
        }
        let palette = (*frame.0).data[1].cast::<u32>();
        for at in 0..256 {
            let colour = bitmap.colours.get(at).copied().unwrap_or(0);
            palette.add(at).write_unaligned(colour);
        }
    }
    let mut packet = ffmpeg::Packet::empty();
    // SAFETY: an open encoder, a frame with its buffers, and an empty packet of ours. The encoder gives a
    // picture's packet at once.
    let made = unsafe {
        let sent = ffi::avcodec_send_frame(context.0, frame.0);
        if sent < 0 {
            sent
        } else {
            ffi::avcodec_receive_packet(context.0, packet.as_mut_ptr())
        }
    };
    if made < 0 {
        return Err(format!(
            "a picture was not written: {}",
            ffmpeg::Error::from(made)
        ));
    }
    Ok(packet.data().map(<[u8]>::to_vec).unwrap_or_default())
}

/// A subtitle encoder, open: what makes test tracks.
pub(crate) struct Encoder {
    context: Context,
}

impl Encoder {
    /// Opens the encoder of this name for a canvas, with an ASS header for one of text.
    pub(crate) fn open(
        name: &str,
        (width, height): (u32, u32),
        header: &str,
    ) -> Result<Encoder, String> {
        let name = CString::new(name).map_err(|_| "an encoder's name with a NUL")?;
        // SAFETY: a lookup in the libraries' static table by a string ended by a NUL.
        let mut context = Context::of(unsafe { ffi::avcodec_find_encoder_by_name(name.as_ptr()) })?;
        let size = c_int::try_from(header.len()).map_err(|_| "a header too long")?;
        // SAFETY: a context of our own, not yet open; the header is the libraries' own memory, ended by a NUL,
        // freed with the context.
        unsafe {
            (*context.0).width = c_int::try_from(width).unwrap_or(0);
            (*context.0).height = c_int::try_from(height).unwrap_or(0);
            (*context.0).time_base = ffi::AVRational { num: 1, den: 1000 };
            let held = allocated(header.as_bytes());
            if held.is_null() {
                return Err("no memory for a header".into());
            }
            (*context.0).subtitle_header = held;
            (*context.0).subtitle_header_size = size;
        }
        context.open()?;
        Ok(Encoder { context })
    }

    /// What a decoder of its packets is set up with.
    pub(crate) fn setup(&self) -> Vec<u8> {
        self.context.extradata()
    }

    /// One packet showing `rects` for `ends_ms`.
    pub(crate) fn encode(&mut self, rects: &[Rect], ends_ms: u32) -> Result<Vec<u8>, String> {
        let mut held = Held::new();
        held.0.end_display_time = ends_ms;
        if !rects.is_empty() {
            // SAFETY: a zeroed array of pointers, freed with the subtitle.
            held.0.rects = unsafe {
                ffi::av_mallocz(rects.len() * size_of::<*mut ffi::AVSubtitleRect>()).cast()
            };
            if held.0.rects.is_null() {
                return Err("no memory for a subtitle".into());
            }
        }
        for rect in rects {
            // SAFETY: a zeroed rectangle and what it points at, all from the libraries' allocator; each is in the
            // array, and counted, before it is filled, so whatever fails is freed with the subtitle.
            unsafe {
                let made =
                    ffi::av_mallocz(size_of::<ffi::AVSubtitleRect>()).cast::<ffi::AVSubtitleRect>();
                if made.is_null() {
                    return Err("no memory for a subtitle".into());
                }
                *held.0.rects.add(held.0.num_rects as usize) = made;
                held.0.num_rects += 1;
                match rect {
                    Rect::Event(event) => {
                        (*made).type_ = ffi::AVSubtitleType::SUBTITLE_ASS;
                        (*made).ass = allocated(event.as_bytes()).cast();
                        if (*made).ass.is_null() {
                            return Err("no memory for a subtitle".into());
                        }
                    }
                    Rect::Picture(bitmap) => {
                        let area = bitmap.width as usize * bitmap.height as usize;
                        if bitmap.indices.len() != area || bitmap.colours.len() > 256 {
                            return Err("a picture that does not add up".into());
                        }
                        (*made).type_ = ffi::AVSubtitleType::SUBTITLE_BITMAP;
                        (*made).x = bitmap.x;
                        (*made).y = bitmap.y;
                        (*made).w = bitmap.width as c_int;
                        (*made).h = bitmap.height as c_int;
                        (*made).nb_colors = bitmap.colours.len() as c_int;
                        if bitmap.forced {
                            (*made).flags = ffi::AV_SUBTITLE_FLAG_FORCED;
                        }
                        (*made).linesize[0] = bitmap.width as c_int;
                        (*made).data[0] = allocated(&bitmap.indices);
                        let mut palette = [0u8; 1024];
                        for (to, colour) in palette
                            .as_chunks_mut::<4>()
                            .0
                            .iter_mut()
                            .zip(&bitmap.colours)
                        {
                            *to = colour.to_ne_bytes();
                        }
                        (*made).data[1] = allocated(&palette);
                        if (*made).data[0].is_null() || (*made).data[1].is_null() {
                            return Err("no memory for a picture".into());
                        }
                    }
                }
            }
        }
        let mut out = alloc::vec![0u8; 1024 * 1024];
        // SAFETY: an open encoder of subtitles, a subtitle of ours, and a buffer of the length said.
        let written = unsafe {
            ffi::avcodec_encode_subtitle(
                self.context.0,
                out.as_mut_ptr(),
                out.len() as c_int,
                &held.0,
            )
        };
        let Ok(written) = usize::try_from(written) else {
            return Err(format!(
                "a subtitle was not written: {}",
                ffmpeg::Error::from(written)
            ));
        };
        out.truncate(written);
        Ok(out)
    }
}

/// Has the reader of `input` pass over every stream but `keep`, reading no more of them than the container makes it.
pub(crate) fn only(input: &mut ffmpeg::format::context::Input, keep: usize) {
    // SAFETY: the open input's context holds `nb_streams` streams, ours for the borrow.
    unsafe {
        let context = input.as_mut_ptr();
        for at in 0..(*context).nb_streams as usize {
            if at != keep {
                (**(*context).streams.add(at)).discard = ffi::AVDiscard::AVDISCARD_ALL;
            }
        }
    }
}
