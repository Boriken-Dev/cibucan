//! The engine on Windows: what decodes here, and opening a run of it.
//!
//! `unsafe` is in the modules that call the system: [`system`], [`gpu`], [`transform`] and [`picture`]. What decides
//! ([`worker`]) and what a caller holds ([`flow`]) has none.

#[allow(unsafe_code)]
mod gpu;
#[allow(unsafe_code)]
mod picture;
#[allow(unsafe_code)]
mod system;
#[allow(unsafe_code)]
mod transform;

mod flow;
mod worker;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::time::Duration;
use std::sync::mpsc;
use std::thread;

use cibucan::guatiao::library::{Object, ProviderError};
use cibucan::{Run, Signal, into_run};
use cibucan_media::PacketDescription;
use cibucan_media::forms::layout;

use crate::bitstream::Codec;
use crate::fault::Fault;
use crate::packets::Packets;
use crate::{Decoder, Decoders, MfConfig, Way};
use flow::{Decoding, Shared};
use system::Platform;
use worker::{Opening, To, Worker};

/// How long the system may take to open a decoder, on the first call of a process its drivers too.
const OPENING: Duration = Duration::from_secs(30);

/// Runs `work` on a thread of its own and waits for its answer, no longer than [`OPENING`]: the caller's thread may
/// be in any of COM's apartments, and a driver may never answer.
fn apart<T: Send + 'static>(
    what: &str,
    work: impl FnOnce(mpsc::SyncSender<T>) + Send + 'static,
) -> Result<T, Fault> {
    let (tell, told) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("cibucan-mf".to_string())
        .spawn(move || work(tell))
        .map_err(|error| Fault::internal(format!("no thread for {what}: {error}")))?;
    told.recv_timeout(OPENING).map_err(|_| {
        Fault::gone(format!(
            "{what} did not answer in {} seconds",
            OPENING.as_secs()
        ))
    })
}

/// Every decoder looked for, found or not, each opened to be sure.
pub(crate) fn find(config: &MfConfig) -> Decoders {
    let device = config.device.clone();
    let found = apart("Media Foundation", move |tell| {
        let _ = tell.send(look(device.as_deref()));
    });
    match found {
        Ok(Ok(found)) => found,
        Ok(Err(fault)) | Err(fault) => Decoders {
            device: None,
            found: Vec::new(),
            why: Some(fault.message().to_string()),
        },
    }
}

fn look(device: Option<&str>) -> Result<Decoders, Fault> {
    let platform = Platform::start()?;
    let gpu = gpu::Gpu::open(&platform, device).map(Arc::new);
    let open = |codec, gpu: Option<&Arc<gpu::Gpu>>| {
        let wanted = transform::Wanted {
            codec,
            size: (1920, 1080),
            low_latency: false,
        };
        transform::Transform::open(&platform, gpu, wanted).map(|transform| transform.name.clone())
    };
    let mut found = Vec::new();
    for codec in Codec::ALL {
        let (name, layouts) = match &gpu {
            Ok(gpu) => {
                let layouts = [(false, layout::NV12), (true, layout::P010)]
                    .into_iter()
                    .filter(|(ten, _)| gpu.decodes(codec, *ten))
                    .map(|(_, layout)| layout.to_string())
                    .collect();
                (open(codec, Some(gpu)), layouts)
            }
            Err(fault) => (Err(fault.clone()), Vec::new()),
        };
        found.push(Decoder::of(codec, true, name, layouts));
        let layouts = match codec {
            Codec::H264 => alloc::vec![layout::NV12.to_string()],
            Codec::Hevc | Codec::Av1 => {
                alloc::vec![layout::NV12.to_string(), layout::P010.to_string()]
            }
        };
        found.push(Decoder::of(codec, false, open(codec, None), layouts));
    }
    Ok(Decoders {
        device: gpu.ok().map(|gpu| (gpu.name.clone(), gpu.luid.clone())),
        found,
        why: None,
    })
}

/// Tells whoever waits that the thread is gone, however it ends.
struct Leaving(Arc<Shared>);

impl Drop for Leaving {
    fn drop(&mut self) {
        self.0.finish(Some(Fault::internal(
            "the thread of a decoder ended before its work".to_string(),
        )));
        self.0.leave();
    }
}

pub(crate) fn open(
    config: &MfConfig,
    way: Way,
    codec: Codec,
    packets: PacketDescription,
    signal: Object<dyn Signal>,
) -> Result<Object<dyn Run>, ProviderError> {
    let opening = Opening {
        codec,
        packets: Packets::read(codec, packets)?,
        to: match way {
            Way::Memory => To::Memory,
            Way::Surface => To::Surface {
                held: config.surfaces,
            },
            Way::Software => To::Software,
        },
        device: config.device.clone(),
        low_latency: config.low_latency,
    };
    let shared = Arc::new(Shared::new(signal)?);
    let theirs = Arc::clone(&shared);
    let opened = apart(&opened_name(codec), move |tell| {
        let leaving = Leaving(theirs);
        let mut worker = match Worker::open(&leaving.0, opening) {
            Ok(worker) => worker,
            Err(fault) => {
                let _ = tell.send(Err(fault));
                return;
            }
        };
        if tell.send(Ok(())).is_err() {
            return;
        }
        let fault = worker.run().err();
        // What the run holds goes before it says it is over: a caller told so may look for what is still held.
        drop(worker);
        leaving.0.finish(fault);
    });
    match opened {
        Ok(Ok(())) => Ok(into_run(Decoding::new(shared, codec))),
        Ok(Err(fault)) => Err(fault.into()),
        Err(fault) => {
            shared.stop();
            Err(fault.into())
        }
    }
}

fn opened_name(codec: Codec) -> String {
    format!("the {} decoder", codec.spoken())
}
