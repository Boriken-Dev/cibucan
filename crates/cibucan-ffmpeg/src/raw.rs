//! What the published bindings to FFmpeg's libraries have no word for,
//! said to the libraries directly.
//!
//! This is the one file of the crate that is `unsafe`, and it is kept
//! to what a stream handed on as it is into MP4 or Matroska needs: both
//! want a stream described once, up front, in their own terms, and the
//! bindings can neither forget what another container called a codec
//! nor write a description into a stream's parameters. Each function
//! here is safe to call: what it is given owns what it points at.

use ffmpeg_next as ffmpeg;

use ffmpeg::{codec, ffi, format};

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

/// Whether a stream's parameters carry its description: what a decoder
/// is given before the first frame.
pub(crate) fn described(parameters: &codec::Parameters) -> bool {
    // SAFETY: the pointer is to what `parameters` holds, alive for the
    // borrow; only two plain fields are read.
    unsafe {
        let parameters = parameters.as_ptr();
        !(*parameters).extradata.is_null() && (*parameters).extradata_size > 0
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
