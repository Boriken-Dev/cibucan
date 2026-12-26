//! The graphics device a run decodes on: what its driver decodes, and pictures copied out of its memory.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use std::sync::{Mutex, PoisonError};

use cibucan_media::surface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0, D3D11_DECODER_PROFILE_H264_VLD_NOFGT,
    D3D11_DECODER_PROFILE_HEVC_VLD_MAIN, D3D11_DECODER_PROFILE_HEVC_VLD_MAIN10,
    D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11_VIDEO_DECODER_CONFIG,
    D3D11_VIDEO_DECODER_DESC, D3D11CreateDevice, ID3D11Device, ID3D11Device4, ID3D11DeviceContext,
    ID3D11Multithread, ID3D11Texture2D, ID3D11VideoDevice,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_WAS_STILL_DRAWING, IDXGIAdapter, IDXGIDevice2, IDXGIFactory1,
};
use windows::Win32::Media::MediaFoundation::{IMFDXGIDeviceManager, MFCreateDXGIDeviceManager};
use windows::core::{GUID, Interface};

use super::system::{Event, Platform, said, words};
use crate::bitstream::Codec;
use crate::fault::Fault;

/// A device of Direct3D 11 with a video decoder, multithread protected, and the manager a transform is given it
/// through.
pub(crate) struct Gpu {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    guard: ID3D11Multithread,
    video: ID3D11VideoDevice,
    queue: IDXGIDevice2,
    manager: IMFDXGIDeviceManager,
    /// Set when the device goes: the driver was reset, updated or taken out.
    removed: Event,
    removed_cookie: Option<(ID3D11Device4, u32)>,
    /// The adapter as a person knows it.
    pub(crate) name: String,
    /// The adapter as a description names it.
    pub(crate) luid: String,
    _platform: Arc<Platform>,
}

// SAFETY: every interface held may be called from any thread: Direct3D's are free-threaded with the context
// protected (`SetMultithreadProtected`), and the device manager is made to be shared between threads.
unsafe impl Send for Gpu {}
// SAFETY: as above.
unsafe impl Sync for Gpu {}

impl core::fmt::Debug for Gpu {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Gpu")
            .field("name", &self.name)
            .field("luid", &self.luid)
            .finish_non_exhaustive()
    }
}

/// The context's lock, held around a sequence of calls on it.
struct Sequence<'a>(&'a ID3D11Multithread);

impl Drop for Sequence<'_> {
    fn drop(&mut self) {
        // SAFETY: matches the `Enter` this was made with.
        unsafe { self.0.Leave() };
    }
}

fn adapter_of(luid: &str) -> Result<IDXGIAdapter, Fault> {
    // SAFETY: plain calls; the factory and adapters are released by their wrappers.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()
            .map_err(|error| said("the adapters could not be listed", &error))?;
        let mut at = 0;
        while let Ok(adapter) = factory.EnumAdapters1(at) {
            at += 1;
            if let Ok(about) = adapter.GetDesc1()
                && surface::luid(about.AdapterLuid.HighPart, about.AdapterLuid.LowPart) == luid
            {
                return adapter
                    .cast()
                    .map_err(|error| said("the adapter could not be used", &error));
            }
        }
    }
    Err(Fault::unsupported(format!(
        "this machine has no graphics adapter `{luid}`"
    )))
}

impl Gpu {
    /// A device of the adapter `luid` names, or of the one the system puts first.
    pub(crate) fn open(platform: &Arc<Platform>, luid: Option<&str>) -> Result<Gpu, Fault> {
        let adapter = luid.map(adapter_of).transpose()?;
        let kind = if adapter.is_some() {
            D3D_DRIVER_TYPE_UNKNOWN
        } else {
            D3D_DRIVER_TYPE_HARDWARE
        };
        let mut device = None;
        // SAFETY: `device` is written before it is read; everything made is released by its wrapper.
        unsafe {
            D3D11CreateDevice(
                adapter.as_ref(),
                kind,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
        }
        .map_err(|error| {
            Fault::unsupported(format!(
                "no graphics device that decodes video could be opened: {}",
                words(&error)
            ))
        })?;
        let device: ID3D11Device =
            device.ok_or_else(|| Fault::internal("a graphics device of nothing".into()))?;
        let told = |error: windows::core::Error| said("the graphics device is not usable", &error);
        // SAFETY: plain calls on the device just made, before anything else has it.
        unsafe {
            let guard: ID3D11Multithread = device.cast().map_err(told)?;
            let _ = guard.SetMultithreadProtected(true);
            let context = device.GetImmediateContext().map_err(told)?;
            let video: ID3D11VideoDevice = device.cast().map_err(told)?;
            let queue: IDXGIDevice2 = device.cast().map_err(told)?;
            let about = queue
                .GetAdapter()
                .and_then(|adapter| adapter.GetDesc())
                .map_err(told)?;
            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager).map_err(told)?;
            let manager =
                manager.ok_or_else(|| Fault::internal("a device manager of nothing".into()))?;
            manager.ResetDevice(&device, token).map_err(told)?;
            let removed = Event::new()?;
            let removed_cookie = device.cast::<ID3D11Device4>().ok().and_then(|device| {
                let cookie = device.RegisterDeviceRemovedEvent(removed.handle()).ok()?;
                Some((device, cookie))
            });
            let name = about
                .Description
                .iter()
                .position(|unit| *unit == 0)
                .unwrap_or(about.Description.len());
            Ok(Gpu {
                name: String::from_utf16_lossy(&about.Description[..name]),
                luid: surface::luid(about.AdapterLuid.HighPart, about.AdapterLuid.LowPart),
                device,
                context,
                guard,
                video,
                queue,
                manager,
                removed,
                removed_cookie,
                _platform: Arc::clone(platform),
            })
        }
    }

    pub(crate) fn manager(&self) -> &IMFDXGIDeviceManager {
        &self.manager
    }

    /// Set when the device goes.
    pub(crate) fn removed(&self) -> &Event {
        &self.removed
    }

    /// Nothing while the device works; why it went, once it did.
    pub(crate) fn alive(&self) -> Result<(), Fault> {
        // SAFETY: a plain call.
        unsafe { self.device.GetDeviceRemovedReason() }.map_err(|error| {
            Fault::gone(format!(
                "the graphics device `{}` went away: {}",
                self.name,
                words(&error)
            ))
        })
    }

    /// Whether the driver decodes `codec` at 8 or 10 bits, as it lists its own profiles.
    pub(crate) fn decodes(&self, codec: Codec, ten: bool) -> bool {
        let Some((profile, format)) = profile(codec, ten) else {
            return false;
        };
        // SAFETY: plain calls; the profile outlives them.
        unsafe {
            (0..self.video.GetVideoDecoderProfileCount())
                .any(|at| self.video.GetVideoDecoderProfile(at).ok() == Some(profile))
                && self
                    .video
                    .CheckVideoDecoderFormat(&profile, format)
                    .is_ok_and(|yes| yes.as_bool())
        }
    }

    /// Whether it decodes pictures of this size too, found by making a decoder of it: a driver has a smallest and a
    /// largest, may list its configurations at any size, and a transform handed one outside them decodes on the
    /// processor without saying so, into textures like the driver's.
    pub(crate) fn decodes_at(&self, codec: Codec, ten: bool, width: u32, height: u32) -> bool {
        let Some((profile, format)) = profile(codec, ten) else {
            return false;
        };
        let asked = D3D11_VIDEO_DECODER_DESC {
            Guid: profile,
            SampleWidth: width,
            SampleHeight: height,
            OutputFormat: format,
        };
        let mut way = D3D11_VIDEO_DECODER_CONFIG::default();
        // SAFETY: plain calls; the records outlive them, and the decoder made is released at once.
        unsafe {
            self.video
                .GetVideoDecoderConfig(&asked, 0, &mut way)
                .and_then(|()| self.video.CreateVideoDecoder(&asked, &way))
        }
        .is_ok()
    }

    /// Holds the context for a sequence of calls, so one on another thread does not fall between them.
    fn sequence(&self) -> Sequence<'_> {
        // SAFETY: matched by `Leave` when the answer is dropped.
        unsafe { self.guard.Enter() };
        Sequence(&self.guard)
    }

    fn texture(&self, shape: Drawn, whose: Whose) -> Result<ID3D11Texture2D, Fault> {
        let (usage, bind, access) = match whose {
            Whose::Processor => (D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0),
            // What a shader reads, and what the video processor takes in: it refuses a texture nothing draws to.
            Whose::Receiver => (
                D3D11_USAGE_DEFAULT,
                D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0,
                0,
            ),
        };
        let about = D3D11_TEXTURE2D_DESC {
            Width: shape.width,
            Height: shape.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: shape.format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: usage,
            BindFlags: bind as u32,
            CPUAccessFlags: access as u32,
            MiscFlags: 0,
        };
        let mut texture = None;
        // SAFETY: `about` outlives the call; the texture is released by its wrapper.
        unsafe {
            self.device
                .CreateTexture2D(&about, None, Some(&mut texture))
        }
        .map_err(|error| said("no memory to copy a picture into", &error))?;
        texture.ok_or_else(|| Fault::internal("a texture of nothing".into()))
    }

    /// Queues a copy into all of `to`, which is of `shape`, out of slice `slice` of `from`, beginning at its column
    /// `left` and row `top`.
    fn queue(
        &self,
        to: &ID3D11Texture2D,
        shape: Drawn,
        from: &ID3D11Texture2D,
        slice: u32,
        (left, top): (u32, u32),
    ) {
        let part = D3D11_BOX {
            left,
            top,
            front: 0,
            right: left + shape.width,
            bottom: top + shape.height,
            back: 1,
        };
        let _sequence = self.sequence();
        // SAFETY: both textures are of this device and alike in format, the box is as large as the one copied into and
        // lies in the other, and a texture has the slices its decoder numbered.
        unsafe {
            self.context
                .CopySubresourceRegion(to, 0, 0, 0, 0, from, slice, Some(&part));
        }
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        if let Some((device, cookie)) = self.removed_cookie.take() {
            // SAFETY: the cookie this device gave, given back once, before the event is closed.
            unsafe { device.UnregisterDeviceRemoved(cookie) };
        }
    }
}

fn profile(codec: Codec, ten: bool) -> Option<(GUID, DXGI_FORMAT)> {
    let profile = match (codec, ten) {
        (Codec::H264, false) => D3D11_DECODER_PROFILE_H264_VLD_NOFGT,
        (Codec::H264, true) => return None,
        (Codec::Hevc, false) => D3D11_DECODER_PROFILE_HEVC_VLD_MAIN,
        (Codec::Hevc, true) => D3D11_DECODER_PROFILE_HEVC_VLD_MAIN10,
        (Codec::Av1, _) => D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0,
    };
    let format = if ten {
        DXGI_FORMAT_P010
    } else {
        DXGI_FORMAT_NV12
    };
    Some((profile, format))
}

/// What a texture is for.
#[derive(Debug, Clone, Copy)]
enum Whose {
    /// The processor reads it.
    Processor,
    /// It stays on the device, for whoever is given it.
    Receiver,
}

/// A texture's format and size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Drawn {
    format: DXGI_FORMAT,
    width: u32,
    height: u32,
}

impl Drawn {
    fn of(texture: &ID3D11Texture2D) -> Drawn {
        let mut about = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: a plain call that fills `about`.
        unsafe { texture.GetDesc(&mut about) };
        Drawn {
            format: about.Format,
            width: about.Width,
            height: about.Height,
        }
    }
}

/// Things used again once given back, all of one shape.
#[derive(Debug)]
struct Kept<T>(Mutex<Vec<(Drawn, T)>>);

impl<T> Default for Kept<T> {
    fn default() -> Kept<T> {
        Kept(Mutex::new(Vec::new()))
    }
}

impl<T> Kept<T> {
    /// One of `shape`, if one is kept; those of another shape go.
    fn take(&self, shape: Drawn) -> Option<T> {
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        kept.retain(|(of, _)| *of == shape);
        kept.pop().map(|(_, one)| one)
    }

    fn give_back(&self, shape: Drawn, one: T, most: usize) {
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if kept.len() < most {
            kept.push((shape, one));
        }
    }
}

/// The run's own textures for pictures that stay on the device. A decoder has only so many, and waits for ever inside
/// the system once a receiver holds them all.
#[derive(Debug, Default)]
pub(crate) struct Own(Kept<ID3D11Texture2D>);

/// A picture in a texture of the run's own, which is used for another once this is dropped.
#[derive(Debug)]
pub(crate) struct OnDevice {
    texture: Option<ID3D11Texture2D>,
    shape: Drawn,
    most: usize,
    back: Arc<Own>,
    /// Keeps the device, and Media Foundation with it.
    _gpu: Arc<Gpu>,
}

// SAFETY: a texture is of a device that is free-threaded, its context protected.
unsafe impl Send for OnDevice {}
// SAFETY: as above.
unsafe impl Sync for OnDevice {}

impl Own {
    /// Queues a copy of the part of `from` that begins at `corner` and is of `size`, both even, and gives it at once:
    /// the device does its work in the order it is given. `most` are kept for use again.
    pub(crate) fn copy(
        self: &Arc<Own>,
        gpu: &Arc<Gpu>,
        from: &ID3D11Texture2D,
        slice: u32,
        corner: (u32, u32),
        size: (u32, u32),
        most: u32,
    ) -> Result<OnDevice, Fault> {
        let shape = Drawn {
            width: size.0,
            height: size.1,
            ..Drawn::of(from)
        };
        let texture = match self.0.take(shape) {
            Some(texture) => texture,
            None => gpu.texture(shape, Whose::Receiver)?,
        };
        gpu.queue(&texture, shape, from, slice, corner);
        // SAFETY: a plain call on a protected context. A receiver may wait for the picture without a call of its own
        // on this context.
        unsafe { gpu.context.Flush() };
        Ok(OnDevice {
            texture: Some(texture),
            shape,
            most: most as usize,
            back: Arc::clone(self),
            _gpu: Arc::clone(gpu),
        })
    }
}

impl OnDevice {
    /// The texture, as a unit carries it: good while `self` is.
    pub(crate) fn raw(&self) -> *mut u8 {
        self.texture
            .as_ref()
            .map_or(core::ptr::null_mut(), |texture| texture.as_raw().cast())
    }
}

impl Drop for OnDevice {
    fn drop(&mut self) {
        if let Some(texture) = self.texture.take() {
            self.back.0.give_back(self.shape, texture, self.most);
        }
    }
}

/// A texture the processor can read, that a picture is copied into.
struct Landing {
    texture: ID3D11Texture2D,
    done: Event,
}

/// Textures to copy into on the way to memory.
#[derive(Default)]
pub(crate) struct Landings(Kept<Landing>);

/// As many as are kept unused: what is on its way at once, and a few a reader holds for a moment.
const KEPT: usize = 8;

impl Landings {
    /// Queues a copy of slice `slice` of `from`, all of it or the `part` of that side at its first corner: the
    /// decoder's own texture may be used again at once, since the device does its work in the order it is given.
    pub(crate) fn copy(
        self: &Arc<Landings>,
        gpu: &Arc<Gpu>,
        from: &ID3D11Texture2D,
        slice: u32,
        part: Option<u32>,
    ) -> Result<Copying, Fault> {
        let all = Drawn::of(from);
        let shape = part.map_or(all, |part| Drawn {
            width: part.min(all.width),
            height: part.min(all.height),
            ..all
        });
        let landing = match self.0.take(shape) {
            Some(landing) => landing,
            None => Landing {
                texture: gpu.texture(shape, Whose::Processor)?,
                done: Event::new()?,
            },
        };
        gpu.queue(&landing.texture, shape, from, slice, (0, 0));
        let copying = Copying {
            landing,
            shape,
            gpu: Arc::clone(gpu),
            back: Arc::clone(self),
        };
        copying.arm()?;
        Ok(copying)
    }
}

/// A picture on its way out of the device's memory.
pub(crate) struct Copying {
    landing: Landing,
    shape: Drawn,
    gpu: Arc<Gpu>,
    back: Arc<Landings>,
}

impl Copying {
    /// Set once the device has done what it was given before the last [`arm`](Copying::arm).
    pub(crate) fn done(&self) -> &Event {
        &self.landing.done
    }

    /// Asks the device to say when it is past here, and sends it on its way.
    pub(crate) fn arm(&self) -> Result<(), Fault> {
        // SAFETY: the event is open while `self` is; the system holds its own reference to it.
        unsafe { self.gpu.queue.EnqueueSetEvent(self.landing.done.handle()) }
            .map_err(|error| said("the graphics device took no more work", &error))
    }

    /// The picture, when it has arrived; itself again when it has not.
    pub(crate) fn arrived(self) -> Result<Result<Landed, Copying>, Fault> {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: the texture is one the processor may read, and is not mapped: it came from `copy`.
        let answer = unsafe {
            self.gpu.context.Map(
                &self.landing.texture,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut mapped),
            )
        };
        match answer {
            Ok(()) => Ok(Ok(Landed {
                rows: self.shape.height as usize,
                pitch: mapped.RowPitch as usize,
                data: mapped.pData.cast(),
                landing: Some(self.landing),
                shape: self.shape,
                gpu: self.gpu,
                back: self.back,
            })),
            Err(error) if error.code() == DXGI_ERROR_WAS_STILL_DRAWING => Ok(Err(self)),
            Err(error) => {
                self.gpu.alive()?;
                Err(said("a picture could not be read back", &error))
            }
        }
    }
}

/// A picture in memory the processor reads, until it is dropped.
pub(crate) struct Landed {
    /// Its first byte: light, then colour after [`rows`](Landed::rows) rows.
    pub(crate) data: *mut u8,
    /// The bytes from one row to the next.
    pub(crate) pitch: usize,
    /// The rows of light, those outside the picture too.
    pub(crate) rows: usize,
    landing: Option<Landing>,
    shape: Drawn,
    gpu: Arc<Gpu>,
    back: Arc<Landings>,
}

// SAFETY: `data` is memory mapped for reading until `drop`, which any thread may do: the context is protected.
unsafe impl Send for Landed {}
// SAFETY: as above; through `&Landed` it is only read.
unsafe impl Sync for Landed {}

impl Drop for Landed {
    fn drop(&mut self) {
        let Some(landing) = self.landing.take() else {
            return;
        };
        // SAFETY: mapped by `arrived`, and let go once.
        unsafe { self.gpu.context.Unmap(&landing.texture, 0) };
        self.back.0.give_back(self.shape, landing, KEPT);
    }
}
