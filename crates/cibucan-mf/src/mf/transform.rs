//! Media Foundation's decoders: finding the one for a codec, and driving it.
//!
//! There is no "hardware decoder" to look for. The decoders are ordinary transforms that decode on the processor
//! until they are handed a graphics device, and then through its driver; so what is asked here is that a transform
//! says it knows Direct3D 11, that it takes the device, and that it then settles both its types.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::mem::ManuallyDrop;

use windows::Win32::Foundation::E_OUTOFMEMORY;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_DECODER, D3D11_TEXTURE2D_DESC, ID3D11Texture2D,
};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264DecoderMFT, IMFActivate, IMFDXGIBuffer, IMFMediaBuffer, IMFMediaType, IMFSample,
    IMFTransform, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_E_UNSUPPORTED_D3D_TYPE, MF_LOW_LATENCY, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE,
    MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Video, MFSampleExtension_BottomFieldFirst, MFSampleExtension_FrameCorruption,
    MFSampleExtension_Interlaced, MFSampleExtension_RepeatFirstField, MFT_CATEGORY_VIDEO_DECODER,
    MFT_ENUM_FLAG, MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_MESSAGE_TYPE, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoArea, MFVideoFormat_AV1, MFVideoFormat_H264,
    MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoFormat_P010,
    MFVideoInterlace_MixedInterlaceOrProgressive,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::core::{GUID, Interface, PWSTR};

use super::gpu::Gpu;
use super::system::{Platform, said, words};
use crate::bitstream::Codec;
use crate::fault::Fault;

/// How a decoder is opened.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Wanted {
    pub codec: Codec,
    /// The size its first type names, corrected by the stream itself.
    pub size: (u32, u32),
    pub low_latency: bool,
}

/// What the pictures are now, as the decoder says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Frame {
    /// The size coded, padding and all.
    pub width: u32,
    pub height: u32,
    /// The part that is picture.
    pub area: Area,
    pub ten: bool,
    /// The bytes from one row to the next, for pictures in memory.
    pub stride: usize,
}

/// A rectangle of a picture, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Area {
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
}

/// One answer of a decoder asked for a picture.
pub(crate) enum Taken {
    Picture(Decoded),
    /// It needs more input first.
    Nothing,
    /// Its pictures are another size or layout from here: [`Transform::settle`].
    Changed,
}

/// Where a decoded picture is.
pub(crate) enum Place {
    Texture {
        texture: ID3D11Texture2D,
        slice: u32,
    },
    Memory(IMFMediaBuffer),
}

/// A picture as its decoder gave it.
pub(crate) struct Decoded {
    pub place: Place,
    /// The time its input was given with.
    pub ticks: i64,
    /// The decoder made part of it up.
    pub corrupt: bool,
    pub interlaced: bool,
    pub top_first: bool,
    pub repeat: bool,
    /// Holds what it is in out of the decoder's reach until it is dropped.
    pub sample: IMFSample,
}

/// A decoder, its input settled and its output as its stream turns out to be.
pub(crate) struct Transform {
    transform: IMFTransform,
    activate: Option<IMFActivate>,
    pub(crate) name: String,
    codec: Codec,
    gpu: Option<Arc<Gpu>>,
    /// It hands out samples of its own.
    provides: bool,
    needs: u32,
    pub(crate) frame: Frame,
    _platform: Arc<Platform>,
}

/// A decoder that is listed, and not made yet.
struct Candidate {
    name: String,
    /// What makes it, and shuts it down after; none for the H.264 decoder, made by its class.
    activate: Option<IMFActivate>,
}

impl Candidate {
    fn make(&self) -> windows::core::Result<IMFTransform> {
        // SAFETY: plain calls; the class is Media Foundation's own H.264 decoder.
        unsafe {
            match &self.activate {
                Some(activate) => activate.ActivateObject(),
                None => CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER),
            }
        }
    }
}

fn subtype(codec: Codec) -> GUID {
    match codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::Hevc => MFVideoFormat_HEVC,
        Codec::Av1 => MFVideoFormat_AV1,
    }
}

fn candidates(codec: Codec) -> Result<Vec<Candidate>, Fault> {
    if codec == Codec::H264 {
        return Ok(alloc::vec![Candidate {
            name: "Microsoft H.264 decoder".to_string(),
            activate: None,
        }]);
    }
    /// Every kind of transform, those a system hides from a plain listing too.
    const EVERY: MFT_ENUM_FLAG = MFT_ENUM_FLAG(0x3F);
    let takes = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype(codec),
    };
    let mut list: *mut Option<IMFActivate> = core::ptr::null_mut();
    let mut count = 0;
    let mut found = Vec::new();
    // SAFETY: the list is an array of `count` interfaces the caller owns: each is read out once, and the array freed
    // with the allocator the call names.
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            EVERY,
            Some(&takes),
            None,
            &mut list,
            &mut count,
        )
        .map_err(|error| said("the decoders could not be listed", &error))?;
        for at in 0..count as usize {
            let Some(activate) = list.add(at).read() else {
                continue;
            };
            found.push(Candidate {
                name: friendly(&activate).unwrap_or_else(|| codec.spoken().to_string()),
                activate: Some(activate),
            });
        }
        if !list.is_null() {
            CoTaskMemFree(Some(list.cast_const().cast()));
        }
    }
    Ok(found)
}

fn friendly(activate: &IMFActivate) -> Option<String> {
    let (mut text, mut len) = (PWSTR::null(), 0);
    // SAFETY: the text is read before it is freed, once.
    unsafe {
        activate
            .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut text, &mut len)
            .ok()?;
        let name = text.to_string().ok();
        CoTaskMemFree(Some(text.0.cast_const().cast()));
        name
    }
}

impl Transform {
    /// A decoder of `wanted.codec`: through `gpu`'s driver when it is given one, and then never on the processor;
    /// on the processor otherwise.
    pub(crate) fn open(
        platform: &Arc<Platform>,
        gpu: Option<&Arc<Gpu>>,
        wanted: Wanted,
    ) -> Result<Transform, Fault> {
        let spoken = wanted.codec.spoken();
        if let Some(gpu) = gpu
            && !gpu.decodes(wanted.codec, false)
            && !gpu.decodes(wanted.codec, true)
        {
            return Err(Fault::unsupported(format!(
                "the driver of `{}` does not decode {spoken}",
                gpu.name
            )));
        }
        let mut whys = Vec::new();
        for candidate in candidates(wanted.codec)? {
            // One at a time: each that is made must be shut down, which `Transform` does.
            let Ok(transform) = candidate.make() else {
                continue;
            };
            let name = candidate.name.clone();
            match Transform::settled(platform, gpu, wanted, candidate, transform) {
                Ok(transform) => return Ok(transform),
                Err(why) => whys.push(format!("{name}: {}", why.message())),
            }
        }
        if whys.is_empty() {
            let from = match wanted.codec {
                Codec::H264 => "",
                Codec::Hevc | Codec::Av1 => {
                    ": it comes with a video extension of the Microsoft Store, installed for each user"
                }
            };
            return Err(Fault::unsupported(format!(
                "Media Foundation has no {spoken} decoder here{from}"
            )));
        }
        let through = if gpu.is_some() {
            " through the graphics driver"
        } else {
            ""
        };
        Err(Fault::unsupported(format!(
            "no {spoken} decoder here opens{through}: {}",
            whys.join("; ")
        )))
    }

    fn settled(
        platform: &Arc<Platform>,
        gpu: Option<&Arc<Gpu>>,
        wanted: Wanted,
        candidate: Candidate,
        transform: IMFTransform,
    ) -> Result<Transform, Fault> {
        let mut made = Transform {
            transform,
            activate: candidate.activate,
            name: candidate.name,
            codec: wanted.codec,
            gpu: gpu.cloned(),
            provides: false,
            needs: 0,
            frame: Frame::default(),
            _platform: Arc::clone(platform),
        };
        let transform = &made.transform;
        // SAFETY: plain calls on a transform only this thread has; what each is handed outlives it, and the device
        // manager, handed as a pointer, is counted by the transform itself.
        unsafe {
            let attributes = transform
                .GetAttributes()
                .map_err(|error| said("it says nothing of itself", &error))?;
            if attributes.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                return Err(Fault::unsupported(
                    "it runs by events of its own, which this engine does not drive".to_string(),
                ));
            }
            if let Some(gpu) = gpu {
                if attributes.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 0 {
                    return Err(Fault::unsupported(
                        "it decodes on the processor only".to_string(),
                    ));
                }
                // Before any type: the types it offers depend on the device.
                transform
                    .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, gpu.manager().as_raw() as usize)
                    .map_err(|error| said("it did not take the graphics device", &error))?;
            }
            if wanted.low_latency {
                let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            let kind = input_type(wanted)?;
            transform
                .SetInputType(0, &kind, 0)
                .map_err(|error| refused("its input", &error))?;
        }
        made.settle(None)?;
        for message in [
            MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
            MFT_MESSAGE_NOTIFY_START_OF_STREAM,
        ] {
            made.tell(message)
                .map_err(|error| said("it did not start", &error))?;
        }
        Ok(made)
    }

    /// Takes the type the decoder now offers, in the layout of `ten` bits when that is known and offered, else the
    /// first it offers that this engine hands on.
    pub(crate) fn settle(&mut self, ten: Option<bool>) -> Result<(), Fault> {
        let mut offered = Vec::new();
        // SAFETY: plain calls on a transform only this thread has.
        unsafe {
            for at in 0..64 {
                let Ok(kind) = self.transform.GetOutputAvailableType(0, at) else {
                    break;
                };
                match kind.GetGUID(&MF_MT_SUBTYPE) {
                    Ok(guid) if guid == MFVideoFormat_NV12 => offered.push((false, kind)),
                    Ok(guid) if guid == MFVideoFormat_P010 => offered.push((true, kind)),
                    _ => {}
                }
            }
        }
        let at = ten
            .and_then(|ten| offered.iter().position(|(has, _)| *has == ten))
            .unwrap_or(0);
        if at >= offered.len() {
            return Err(Fault::unsupported(format!(
                "the {} decoder gives neither NV12 nor P010 for this stream",
                self.codec.spoken()
            )));
        }
        let (ten, kind) = offered.swap_remove(at);
        self.frame = frame_of(&kind, ten)?;
        // On the processor the H.264 decoder writes as many columns and rows as are shown, counted from the first coded
        // one: shown further in, the last are missing, whatever part its output is asked for.
        if self.gpu.is_none()
            && self.codec == Codec::H264
            && (self.frame.area.left, self.frame.area.top) != (0, 0)
        {
            return Err(Fault::unsupported(format!(
                "{} does not give the whole of a picture shown from inside the coded one, on the processor",
                self.name
            )));
        }
        // SAFETY: as above.
        let info = unsafe {
            self.transform
                .SetOutputType(0, &kind, 0)
                .map_err(|error| refused("its output", &error))?;
            self.transform
                .GetOutputStreamInfo(0)
                .map_err(|error| said("it does not say how it gives pictures", &error))?
        };
        let provides =
            MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0;
        self.provides = info.dwFlags & provides as u32 != 0;
        self.needs = info.cbSize;
        if let Some(gpu) = &self.gpu
            && !gpu.decodes_at(self.codec, ten, self.frame.width, self.frame.height)
        {
            return Err(Fault::unsupported(format!(
                "the driver of `{}` does not decode {} of {}x{}{}",
                gpu.name,
                self.codec.spoken(),
                self.frame.width,
                self.frame.height,
                if ten { " at 10 bits" } else { "" }
            )));
        }
        Ok(())
    }

    /// Gives it a packet: `false` when it takes none before its pictures are taken.
    pub(crate) fn feed(
        &mut self,
        packet: &[u8],
        ticks: i64,
        length: i64,
    ) -> windows::core::Result<bool> {
        let len = u32::try_from(packet.len())
            .map_err(|_| windows::core::Error::from_hresult(E_OUTOFMEMORY))?;
        // SAFETY: the buffer is ours, holds `len` bytes, and is filled before the transform sees it.
        unsafe {
            let buffer = MFCreateMemoryBuffer(len)?;
            let mut to = core::ptr::null_mut();
            buffer.Lock(&mut to, None, None)?;
            core::ptr::copy_nonoverlapping(packet.as_ptr(), to, packet.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(len)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(ticks)?;
            if length > 0 {
                sample.SetSampleDuration(length)?;
            }
            match self.transform.ProcessInput(0, &sample, 0) {
                Ok(()) => Ok(true),
                Err(error) if error.code() == MF_E_NOTACCEPTING => Ok(false),
                Err(error) => Err(error),
            }
        }
    }

    /// The next picture, when there is one.
    pub(crate) fn take(&mut self) -> windows::core::Result<Taken> {
        let given = if self.provides {
            None
        } else {
            Some(self.sample()?)
        };
        let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(given),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0;
        // SAFETY: the record lives across the call; the sample and events in it are taken out once each, whatever
        // was answered.
        let (answer, sample) = unsafe {
            let answer = self.transform.ProcessOutput(0, &mut buffers, &mut status);
            let sample = ManuallyDrop::take(&mut buffers[0].pSample);
            drop(ManuallyDrop::take(&mut buffers[0].pEvents));
            (answer, sample)
        };
        match (answer, sample) {
            (Ok(()), Some(sample)) => decoded(sample).map(Taken::Picture),
            (Ok(()), None) => Ok(Taken::Nothing),
            (Err(error), _) => match error.code() {
                MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(Taken::Nothing),
                MF_E_TRANSFORM_STREAM_CHANGE => Ok(Taken::Changed),
                _ => Err(error),
            },
        }
    }

    /// Asks for every picture it still holds. [`keeps`](Transform::keeps) says what it has left after them.
    pub(crate) fn drain(&mut self) -> Result<(), Fault> {
        self.tell(MFT_MESSAGE_COMMAND_DRAIN)
            .map_err(|error| said("the decoder did not give what it holds", &error))
    }

    /// Whether it still knows the pictures it gave once it was drained, so a packet made from them decodes. The
    /// H.264 and HEVC decoders give nothing from there until a packet that stands alone, and say nothing of it.
    pub(crate) fn keeps(&self) -> bool {
        self.codec == Codec::Av1
    }

    /// Has it forget what it was given.
    pub(crate) fn flush(&mut self) -> Result<(), Fault> {
        self.tell(MFT_MESSAGE_COMMAND_FLUSH)
            .map_err(|error| said("the decoder did not start over", &error))
    }

    fn tell(&self, what: MFT_MESSAGE_TYPE) -> windows::core::Result<()> {
        // SAFETY: a plain call on a transform only this thread has; none of the messages told takes anything.
        unsafe { self.transform.ProcessMessage(what, 0) }
    }

    /// A sample of ours for a decoder that brings none.
    fn sample(&self) -> windows::core::Result<IMFSample> {
        // SAFETY: plain calls on objects just made.
        unsafe {
            let sample = MFCreateSample()?;
            sample.AddBuffer(&MFCreateMemoryBuffer(self.needs)?)?;
            Ok(sample)
        }
    }
}

impl Drop for Transform {
    fn drop(&mut self) {
        let _ = self.tell(MFT_MESSAGE_COMMAND_FLUSH);
        let _ = self.tell(MFT_MESSAGE_NOTIFY_END_STREAMING);
        if self.gpu.is_some() {
            // No manager: it lets go of the one it was given.
            let _ = self.tell(MFT_MESSAGE_SET_D3D_MANAGER);
        }
        if let Some(activate) = &self.activate {
            // SAFETY: a plain call; the transform is not used after it.
            let _ = unsafe { activate.ShutdownObject() };
        }
    }
}

fn refused(what: &str, error: &windows::core::Error) -> Fault {
    if error.code() == MF_E_UNSUPPORTED_D3D_TYPE {
        return Fault::unsupported(format!(
            "the graphics driver does not decode this stream ({what} was refused)"
        ));
    }
    Fault::unsupported(format!("{what} was refused: {}", words(error)))
}

fn input_type(wanted: Wanted) -> Result<IMFMediaType, Fault> {
    let set = || -> windows::core::Result<IMFMediaType> {
        // SAFETY: plain calls on a media type just made.
        unsafe {
            let kind = MFCreateMediaType()?;
            kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            kind.SetGUID(&MF_MT_SUBTYPE, &subtype(wanted.codec))?;
            let (width, height) = wanted.size;
            let size = (u64::from(width) << 32) | u64::from(height);
            kind.SetUINT64(&MF_MT_FRAME_SIZE, size)?;
            // Field-coded streams are refused by some decoders whose input does not say they may come.
            let scan = MFVideoInterlace_MixedInterlaceOrProgressive.0 as u32;
            kind.SetUINT32(&MF_MT_INTERLACE_MODE, scan)?;
            Ok(kind)
        }
    };
    set().map_err(|error| said("its input could not be described", &error))
}

fn frame_of(kind: &IMFMediaType, ten: bool) -> Result<Frame, Fault> {
    // SAFETY: plain reads of a media type; the blob is as long as the record it is read into, whose fields are all
    // plain numbers.
    unsafe {
        let size = kind.GetUINT64(&MF_MT_FRAME_SIZE).map_err(|error| {
            said(
                "the decoder does not say how large its pictures are",
                &error,
            )
        })?;
        let (width, height) = ((size >> 32) as u32, size as u32);
        let mut bytes = [0u8; size_of::<MFVideoArea>()];
        let area = kind
            .GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut bytes, None)
            .is_ok()
            .then(|| core::ptr::read_unaligned(bytes.as_ptr().cast::<MFVideoArea>()))
            .and_then(|area| {
                let area = Area {
                    left: u32::try_from(area.OffsetX.value).ok()?,
                    top: u32::try_from(area.OffsetY.value).ok()?,
                    width: u32::try_from(area.Area.cx).ok()?,
                    height: u32::try_from(area.Area.cy).ok()?,
                };
                let fits = area.width > 0
                    && area.height > 0
                    && area.left.checked_add(area.width)? <= width
                    && area.top.checked_add(area.height)? <= height;
                fits.then_some(area)
            })
            .unwrap_or(Area {
                left: 0,
                top: 0,
                width,
                height,
            });
        let least = width as usize * if ten { 2 } else { 1 };
        let stride = kind
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .map_or(least, |stride| (stride as usize).max(least));
        Ok(Frame {
            width,
            height,
            area,
            ten,
            stride,
        })
    }
}

fn decoded(sample: IMFSample) -> windows::core::Result<Decoded> {
    // SAFETY: plain calls; the texture's pointer comes counted from `GetResource` and is owned by its wrapper.
    unsafe {
        let buffer = sample.GetBufferByIndex(0)?;
        let place = match buffer.cast::<IMFDXGIBuffer>() {
            Ok(on) => {
                let mut texture = core::ptr::null_mut();
                on.GetResource(&ID3D11Texture2D::IID, &mut texture)?;
                Place::Texture {
                    texture: ID3D11Texture2D::from_raw(texture),
                    slice: on.GetSubresourceIndex()?,
                }
            }
            Err(_) => Place::Memory(buffer),
        };
        let says = |key: &GUID| sample.GetUINT32(key).unwrap_or(0) != 0;
        let interlaced = says(&MFSampleExtension_Interlaced);
        Ok(Decoded {
            place,
            ticks: sample.GetSampleTime().unwrap_or(i64::MIN),
            corrupt: says(&MFSampleExtension_FrameCorruption),
            interlaced,
            top_first: interlaced && !says(&MFSampleExtension_BottomFieldFirst),
            repeat: says(&MFSampleExtension_RepeatFirstField),
            sample,
        })
    }
}

/// Whether a decoder of the driver's could have written `texture`.
pub(crate) fn by_decoder(texture: &ID3D11Texture2D) -> bool {
    let mut about = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: a plain call that fills `about`.
    unsafe { texture.GetDesc(&mut about) };
    about.BindFlags & D3D11_BIND_DECODER.0 as u32 != 0
}

/// Gives `read` the bytes of a buffer of a decoder's, rows as far apart as its type says.
pub(crate) fn read_memory<T>(
    buffer: &IMFMediaBuffer,
    read: impl FnOnce(&[u8]) -> T,
) -> windows::core::Result<T> {
    let mut data = core::ptr::null_mut();
    let mut len = 0;
    // SAFETY: the memory is readable for `len` bytes from `Lock` to `Unlock`, and the slice does not outlive them.
    unsafe {
        buffer.Lock(&mut data, None, Some(&mut len))?;
        let answer = read(core::slice::from_raw_parts(data, len as usize));
        buffer.Unlock()?;
        Ok(answer)
    }
}
