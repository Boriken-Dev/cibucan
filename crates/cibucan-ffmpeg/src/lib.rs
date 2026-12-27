#![doc = include_str!("../README.md")]
// One module is `unsafe`, and only with the libraries: what their bindings lack.
#![cfg_attr(not(feature = "library"), forbid(unsafe_code))]
#![cfg_attr(feature = "library", deny(unsafe_code))]

extern crate alloc;

mod arguments;
mod discover;
mod hardware;
#[cfg(feature = "library")]
pub mod library;
pub mod media;
#[cfg(feature = "library")]
#[allow(unsafe_code)]
mod raw;
#[cfg(feature = "library")]
pub mod steps;

pub use arguments::{
    Keyframes, Refusal, Settings, arguments, encoded_video_codec, encoders, output_info,
};
pub use discover::{Ffmpeg, license_of, parse_codecs, parse_hwaccels, render_devices};
pub use hardware::{APIS, Api, Hardware};

use alloc::sync::Arc;
use core::sync::atomic::{AtomicU32, Ordering};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, PoisonError};

use cibucan::Step;
use cibucan_kit::{ByteStep, Fallback, ProcessSession};
use cibucan_media::formats::{Format, codec, known, tag_of};
use cibucan_media::guatiao::library::{Object, ProviderError};
use cibucan_media::guatiao::{FromValue, Provider, Schema, ToValue};
use cibucan_media::limits::{self, Limits, property};
use cibucan_media::{
    Abilities, Ability, ByteConverter, Cost, Device, DeviceFailure, Media, Notice, Session,
    SessionInfo, Spec, ability_for, check_limits, device_kind, error, seek,
};

use crate::media::{ProcessSpec, StreamInfo, TranscoderCapabilities, container};

/// The device id of the processor.
pub const SOFTWARE: &str = "software";

/// How many conversions one device may run at once, by its id.
#[derive(Debug, Clone, Default, PartialEq, Eq, ToValue, FromValue, Schema)]
#[map(crate = ::cibucan_media::guatiao)]
pub struct DeviceBound {
    /// The device's id: `cuda:0`, `vaapi:/dev/dri/renderD128`. One that is not found is tried as well.
    pub device: String,
    /// How many at once; unbounded when absent.
    pub at_once: Option<u32>,
}

/// How the FFmpeg provider is set up. Every field is optional.
#[derive(Debug, Clone, ToValue, FromValue, Schema)]
#[map(crate = ::cibucan_media::guatiao)]
pub struct FfmpegConfig {
    /// The `ffmpeg` program: a path, or a name looked up on `PATH`.
    #[map(default = String::from("ffmpeg"))]
    pub ffmpeg: String,
    /// The speed-for-size preset of the H.264 and H.265 encoders on the processor, `ultrafast` to `veryslow`.
    #[map(default = String::from("veryfast"))]
    pub preset: String,
    /// The rate sound is encoded at, in kilobits per second.
    #[map(default = 160)]
    pub audio_kbps: u32,
    /// Which sound tracks a conversion keeps when the spec does not say: `first`, or `all`, which a transport
    /// stream carries each with its language.
    #[map(default = String::from("first"))]
    pub sound_tracks: String,
    /// How many conversions may run at once. Unbounded when absent.
    pub max_sessions: Option<u32>,
    /// Where pictures are decoded and encoded: `automatic`, on every device that proves it can, then the
    /// processor; `off`, the processor alone; or one device's id, then the processor.
    #[map(default = String::from("automatic"))]
    pub hardware: String,
    /// How many conversions each device may run at once.
    #[map(default)]
    pub devices: Vec<DeviceBound>,
    /// How a conversion the libraries make is run: `worker`, a program of its own started for it; `library`, on
    /// a thread of this process; `command`, never on the libraries. Not said: the worker where its program is
    /// found, else this process. A conversion on a device runs in the worker in both, where there is one.
    pub mode: Option<String>,
    /// The worker's program. Not said, the one installed beside the running program.
    pub worker: Option<String>,
    /// Whether the `ffmpeg` program may run what the libraries cannot make here (a device they do not prove, a
    /// filter they lack). Never taken by itself: off unless the host turns it on, or asks for `mode = "command"`.
    #[map(default)]
    pub command: bool,
    /// How long a conversion on a device may neither take the input offered to it nor give anything, in
    /// milliseconds, before the next device goes on in its place: 30 seconds when not said.
    pub quiet_ms: Option<u32>,
}

impl Default for FfmpegConfig {
    fn default() -> FfmpegConfig {
        let settings = Settings::default();
        FfmpegConfig {
            ffmpeg: "ffmpeg".to_string(),
            preset: settings.preset,
            audio_kbps: settings.audio_kbps,
            sound_tracks: "first".to_string(),
            max_sessions: None,
            hardware: "automatic".to_string(),
            devices: Vec::new(),
            mode: None,
            worker: None,
            command: false,
            quiet_ms: None,
        }
    }
}

/// Whether this build has FFmpeg's libraries, and so converts on them in its own process: they read and write
/// through I/O of this crate's, on every platform.
const HAS_LIBRARY: bool = cfg!(feature = "library");
const IN_PROCESS: bool = HAS_LIBRARY;

/// How a conversion the libraries make is run.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Way {
    /// By this program, started for it.
    Worker(PathBuf),
    /// On a thread of this process.
    Library,
    /// Not on the libraries: by the `ffmpeg` program, which the host asked for.
    Command,
    /// Nowhere: the libraries are not reachable here, and the host did not ask for the program.
    Nothing,
}

/// The worker's program `config` names, else the one installed beside the running program; `None` when it is not
/// there or this build has no libraries.
fn worker_of(config: &FfmpegConfig) -> Option<PathBuf> {
    #[cfg(feature = "library")]
    return match &config.worker {
        Some(named) => Some(PathBuf::from(named)).filter(|program| program.is_file()),
        None => cibucan_kit::beside(library::WORKER)
            .or_else(|| cibucan_kit::beside(library::PACKED_WORKER)),
    };
    #[cfg(not(feature = "library"))]
    {
        let _ = config;
        None
    }
}

impl Way {
    /// The way `config` asks for, or why it cannot be had.
    fn of(config: &FfmpegConfig) -> Result<Way, ProviderError> {
        let without = |mode: &str| {
            error::bad_value(&format!(
                "`mode = \"{mode}\"` needs a build with FFmpeg's libraries; this one has the command alone"
            ))
        };
        let worker = || worker_of(config);
        let missing = || {
            let wanted = config
                .worker
                .as_deref()
                .unwrap_or("beside the running program");
            error::not_found(&format!("the worker's program is not there: {wanted}"))
        };
        match config.mode.as_deref() {
            Some("command") => Ok(Way::Command),
            Some("library") if IN_PROCESS => Ok(Way::Library),
            Some(mode @ ("library" | "worker")) if !HAS_LIBRARY => Err(without(mode)),
            Some("worker") => worker().map(Way::Worker).ok_or_else(missing),
            Some(_) => Err(error::bad_value(
                "`mode` is `worker`, `library` or `command`",
            )),
            None if config.worker.is_some() && HAS_LIBRARY => {
                worker().map(Way::Worker).ok_or_else(missing)
            }
            None => Ok(worker().map_or(
                if IN_PROCESS {
                    Way::Library
                } else {
                    Way::Nothing
                },
                Way::Worker,
            )),
        }
    }
}

/// Where pictures are decoded and encoded.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Choice {
    /// Every device that proves it can, then the processor.
    Automatic,
    /// The processor.
    Off,
    /// This device, then the processor.
    Only(Hardware),
}

/// A device that proved itself, with the picture codecs it encodes.
#[derive(Debug, Clone)]
struct Proven {
    hardware: Hardware,
    encodes: Vec<String>,
    /// Whether the libraries proved it, and convert on it: else the `ffmpeg` program does.
    #[cfg(feature = "library")]
    on_the_libraries: bool,
}

/// What was found of the engine: what it has, the devices that proved themselves and those that failed.
#[derive(Debug, Clone)]
struct Found {
    capabilities: TranscoderCapabilities,
    devices: Vec<Proven>,
}

/// The FFmpeg engine as a byte converter: what [`FfmpegStep`] offers hosts as a step.
#[derive(Debug)]
pub struct FfmpegConverter {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    ffmpeg: Ffmpeg,
    settings: Settings,
    max_sessions: Option<u32>,
    running: Arc<AtomicU32>,
    choice: Choice,
    /// Each device's bound, and how many it runs now.
    bounds: HashMap<String, u32>,
    on_device: Mutex<HashMap<String, Arc<AtomicU32>>>,
    /// What was found, once it was; not kept when nothing could be asked, so an FFmpeg installed later is found.
    found: Mutex<Option<Found>>,
    /// Devices that failed, each with why: never offered again by this provider.
    failures: Mutex<Vec<DeviceFailure>>,
    way: Way,
    /// Whether the host allows the `ffmpeg` program for what the libraries cannot make.
    command: bool,
    /// The worker's program, in every mode where it is there: devices are proved in it, and in mode `library` a
    /// chain on a device runs in it.
    #[cfg(feature = "library")]
    worker: Option<PathBuf>,
    /// The steps on the libraries, which prove the devices.
    #[cfg(feature = "library")]
    steps: Arc<steps::Library>,
    quiet: Option<core::time::Duration>,
}

impl FfmpegConverter {
    /// A converter with this configuration. Nothing is run until asked; a mode that cannot be had is none, and
    /// converts nothing.
    pub fn new(config: FfmpegConfig) -> FfmpegConverter {
        let way = Way::of(&config).unwrap_or(Way::Nothing);
        let command = config.command;
        #[cfg(feature = "library")]
        let worker = worker_of(&config);
        #[cfg(feature = "library")]
        if way == Way::Library {
            // This process's standard error is a host's log.
            library::say(library::Said::Nothing);
        }
        let choice = match config.hardware.as_str() {
            "off" => Choice::Off,
            id => Hardware::of(id).map_or(Choice::Automatic, Choice::Only),
        };
        let bounds = config
            .devices
            .iter()
            .filter_map(|bound| Some((bound.device.clone(), bound.at_once?)))
            .collect();
        FfmpegConverter {
            inner: Arc::new(Inner {
                way,
                command,
                #[cfg(feature = "library")]
                steps: Arc::new(steps::Library::with_worker(worker.clone())),
                #[cfg(feature = "library")]
                worker,
                quiet: config
                    .quiet_ms
                    .map(|ms| core::time::Duration::from_millis(u64::from(ms))),
                ffmpeg: Ffmpeg::new(&config.ffmpeg),
                settings: Settings {
                    preset: config.preset,
                    audio_kbps: config.audio_kbps,
                    hardware: None,
                    every_sound: config.sound_tracks == "all",
                    system: config.hardware != "off",
                    have: Vec::new(),
                },
                max_sessions: config.max_sessions,
                running: Arc::new(AtomicU32::new(0)),
                choice,
                bounds,
                on_device: Mutex::new(HashMap::new()),
                found: Mutex::new(None),
                failures: Mutex::new(Vec::new()),
            }),
        }
    }

    /// How what the libraries convert is run: `worker`, `library`, `command`, or `none` when nothing can run here.
    pub fn mode(&self) -> &'static str {
        match self.inner.way {
            Way::Worker(_) => "worker",
            Way::Library => "library",
            Way::Command => "command",
            Way::Nothing => "none",
        }
    }

    /// How many conversions are running.
    pub fn running(&self) -> u32 {
        self.inner.running.load(Ordering::SeqCst)
    }

    /// The devices that proved themselves, by id.
    pub fn devices(&self) -> Vec<String> {
        match self.inner.found() {
            Ok(found) => found
                .devices
                .iter()
                .map(|proven| proven.hardware.id())
                .collect(),
            Err(_) => Vec::new(),
        }
    }
}

impl TryFrom<FfmpegConfig> for FfmpegConverter {
    type Error = ProviderError;

    fn try_from(config: FfmpegConfig) -> Result<FfmpegConverter, ProviderError> {
        let named = matches!(config.hardware.as_str(), "automatic" | "off");
        if !named && Hardware::of(&config.hardware).is_none() {
            return Err(error::bad_value(
                "`hardware` is `automatic`, `off` or a device's id: `cuda:0`, `vaapi:/dev/dri/renderD128`, \
                 `qsv:/dev/dri/renderD128`, `videotoolbox`, `mf`, `mediacodec`",
            ));
        }
        if let Some(bound) = config
            .devices
            .iter()
            .find(|bound| Hardware::of(&bound.device).is_none())
        {
            return Err(error::bad_value(&format!(
                "`{}` is not a device's id",
                bound.device
            )));
        }
        if !["first", "all"].contains(&config.sound_tracks.as_str()) {
            return Err(error::bad_value("`sound_tracks` is `first` or `all`"));
        }
        Way::of(&config)?;
        Ok(FfmpegConverter::new(config))
    }
}

/// One running conversion, counted until it is dropped.
#[derive(Debug)]
struct Running(Arc<AtomicU32>);

impl Running {
    /// Counts one more on `count`, or says it is full at `bound`.
    fn take(
        count: &Arc<AtomicU32>,
        bound: Option<u32>,
        what: &str,
    ) -> Result<Running, ProviderError> {
        let running = Running(Arc::clone(count));
        let now = count.fetch_add(1, Ordering::SeqCst) + 1;
        if bound.is_some_and(|bound| now > bound) {
            return Err(error::busy(&format!(
                "{what} runs as many conversions as it may"
            )));
        }
        Ok(running)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Why nothing converts: no libraries here, and the program not asked for.
const NOTHING: &str = "FFmpeg's libraries are not reachable here (no worker beside the program, no build on them in \
                       this process), and the `ffmpeg` program runs only when the host asks: `mode = \"command\"` or \
                       `command = true`";

/// The picture codecs a device can be proved to encode, in the order they are tried.
const PICTURE_CODECS: [&str; 4] = [codec::H264, codec::HEVC, codec::AV1, codec::MPEG2];
/// The sound codecs this provider encodes.
const SOUND_CODECS: [&str; 6] = [
    codec::AAC,
    codec::AC3,
    codec::EAC3,
    codec::MP2,
    codec::MP3,
    codec::OPUS,
];

impl Inner {
    /// What the engine is: asked once, with each device proved then.
    fn found(&self) -> Result<Found, String> {
        let mut known = self.found.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(found) = known.as_ref() {
            return Ok(found.clone());
        }
        let capabilities = self.capabilities()?;
        let devices = self.prove(&capabilities);
        let found = Found {
            capabilities,
            devices,
        };
        *known = Some(found.clone());
        Ok(found)
    }

    /// Whether the `ffmpeg` program may run: the host asked for it.
    fn command_allowed(&self) -> bool {
        self.way == Way::Command || self.command
    }

    /// What the libraries have where conversions run on them; with the program allowed, what it has, or the
    /// libraries' when there is no program.
    fn capabilities(&self) -> Result<TranscoderCapabilities, String> {
        if self.command_allowed() {
            let of_the_command = self.ffmpeg.capabilities();
            #[cfg(feature = "library")]
            if of_the_command.is_err()
                && self.way != Way::Command
                && let Ok(of_the_libraries) = library::capabilities()
            {
                return Ok(of_the_libraries);
            }
            return of_the_command.map_err(|failed| failed.to_string());
        }
        #[cfg(feature = "library")]
        if self.way != Way::Nothing {
            return library::capabilities();
        }
        Err(NOTHING.to_string())
    }

    /// The devices there may be, by what the build was made with and what this machine has.
    fn candidates(&self, capabilities: &TranscoderCapabilities) -> Vec<Hardware> {
        let has = |method: &str| capabilities.hwaccels.iter().any(|have| have == method);
        let encoder = |name: &str| capabilities.encoders.iter().any(|have| have.name == name);
        let mut found = Vec::new();
        match &self.choice {
            Choice::Off => return found,
            Choice::Only(device) => return vec![device.clone()],
            Choice::Automatic => {}
        }
        if has("cuda") {
            found.push(Hardware {
                api: Api::Cuda,
                device: Some("0".to_string()),
            });
        }
        let nodes = render_devices(Path::new("/dev/dri"), &capabilities.hwaccels);
        for api in [Api::Qsv, Api::Vaapi] {
            for node in nodes
                .iter()
                .filter(|node| node.hwaccels.iter().any(|have| have == api.name()))
            {
                found.push(Hardware {
                    api,
                    device: Some(node.id.clone()),
                });
            }
        }
        let alone = [
            (
                Api::VideoToolbox,
                cfg!(target_os = "macos") && has("videotoolbox"),
            ),
            (Api::MediaFoundation, cfg!(windows) && encoder("h264_mf")),
            (
                Api::MediaCodec,
                cfg!(target_os = "android") && has("mediacodec"),
            ),
        ];
        for (api, there) in alone {
            if there {
                found.push(Hardware { api, device: None });
            }
        }
        // Devices given a bound are tried whether or not they were found.
        for id in self.bounds.keys() {
            if let Some(device) = Hardware::of(id).filter(|device| !found.contains(device)) {
                found.push(device);
            }
        }
        found
    }

    /// The devices the libraries proved, each the one they open when none is named.
    #[cfg(feature = "library")]
    fn proven_on_the_libraries(&self) -> Vec<Proven> {
        if self.choice == Choice::Off || !matches!(self.way, Way::Worker(_) | Way::Library) {
            return Vec::new();
        }
        let Ok(found) = self.steps.found() else {
            return Vec::new();
        };
        let nodes = ["vaapi", "qsv"].map(str::to_string);
        let node = render_devices(Path::new("/dev/dri"), &nodes)
            .first()
            .map(|node| node.id.clone());
        let mut proven = Vec::new();
        for api in APIS {
            let device = match api {
                Api::Cuda => Some("0".to_string()),
                Api::Qsv | Api::Vaapi if node.is_none() => continue,
                Api::Qsv | Api::Vaapi => node.clone(),
                _ => None,
            };
            let hardware = Hardware { api, device };
            let chosen = matches!(&self.choice, Choice::Only(only) if *only == hardware);
            if !chosen && self.choice != Choice::Automatic {
                continue;
            }
            let mut encodes = Vec::new();
            for codec in PICTURE_CODECS {
                let Some(encoder) = api.encoder(codec) else {
                    continue;
                };
                if found.encoders.iter().any(|have| have.name == encoder) {
                    encodes.push(codec.to_string());
                } else if chosen
                    && let Some(why) = found.failed.iter().find(|why| why.contains(encoder))
                {
                    self.failed(&hardware.id(), &format!("encode {codec}"), why);
                }
            }
            if !encodes.is_empty() {
                proven.push(Proven {
                    hardware,
                    encodes,
                    on_the_libraries: true,
                });
            }
        }
        proven
    }

    /// Proves each device: on the libraries, and where the program is allowed those they did not prove, with a
    /// second of a test picture per codec its build encodes. What fails is remembered with why.
    fn prove(&self, capabilities: &TranscoderCapabilities) -> Vec<Proven> {
        #[cfg(feature = "library")]
        let mut proven = self.proven_on_the_libraries();
        #[cfg(not(feature = "library"))]
        let mut proven: Vec<Proven> = Vec::new();
        if !self.command_allowed() {
            return proven;
        }
        for device in self.candidates(capabilities) {
            if proven.iter().any(|proven| proven.hardware == device) {
                continue;
            }
            let mut encodes = Vec::new();
            for codec in PICTURE_CODECS {
                let Some(encoder) = device.api.encoder(codec) else {
                    continue;
                };
                if !capabilities
                    .encoders
                    .iter()
                    .any(|have| have.name == encoder)
                {
                    continue;
                }
                match self.ffmpeg.proves(&device, encoder) {
                    Ok(()) => encodes.push(codec.to_string()),
                    Err(reason) => self.failed(&device.id(), &format!("encode {codec}"), &reason),
                }
            }
            if !encodes.is_empty() {
                proven.push(Proven {
                    hardware: device,
                    encodes,
                    #[cfg(feature = "library")]
                    on_the_libraries: false,
                });
            }
        }
        proven
    }

    /// Remembers that `device` failed at `tried`, and why.
    fn failed(&self, device: &str, tried: &str, reason: &str) {
        let mut failures = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        failures.push(DeviceFailure {
            device: device.to_string(),
            tried: tried.to_string(),
            reason: reason.trim().to_string(),
        });
    }

    /// Whether `device` failed since it proved itself.
    fn has_failed(&self, device: &str) -> bool {
        let failures = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        failures.iter().any(|failure| failure.device == device)
    }

    /// Whether the build has the encoder `name`.
    fn has_encoder(&self, found: &Found, name: &str) -> bool {
        found
            .capabilities
            .encoders
            .iter()
            .any(|have| have.name == name)
    }

    /// What it can do, from what was found.
    fn abilities_of(&self, found: &Found) -> Vec<Ability> {
        let encodes = |codec: &str| {
            let have: Vec<String> = found
                .capabilities
                .encoders
                .iter()
                .map(|have| have.name.clone())
                .collect();
            let name = arguments::own_video_encoder(codec, &have)
                .or_else(|| arguments::audio_encoder(codec));
            name.is_some_and(|name| self.has_encoder(found, name))
        };
        let pictures: Vec<&str> = PICTURE_CODECS
            .iter()
            .copied()
            .filter(|codec| encodes(codec))
            .collect();
        let sounds: Vec<&str> = SOUND_CODECS
            .iter()
            .copied()
            .filter(|codec| encodes(codec))
            .collect();
        let offered: Vec<&Proven> = found
            .devices
            .iter()
            .filter(|proven| !self.has_failed(&proven.hardware.id()))
            .collect();
        let software = Device {
            id: SOFTWARE.to_string(),
            name: "the processor".to_string(),
            kind: device_kind::SOFTWARE.to_string(),
            decodes: PICTURE_CODECS
                .iter()
                .map(|codec| codec.to_string())
                .collect(),
            encodes: pictures.iter().map(|codec| codec.to_string()).collect(),
            at_once: None,
        };
        let mut devices = vec![software.clone()];
        devices.extend(offered.iter().map(|proven| {
            Device {
                id: proven.hardware.id(),
                name: proven.hardware.name(),
                kind: device_kind::HARDWARE.to_string(),
                // Decoded on the device where it can be; FFmpeg decodes on the processor what it cannot.
                decodes: PICTURE_CODECS
                    .iter()
                    .map(|codec| codec.to_string())
                    .collect(),
                encodes: proven.encodes.clone(),
                at_once: self.bounds.get(&proven.hardware.id()).copied(),
            }
        }));
        let tags = |codecs: &[&str]| {
            codecs
                .iter()
                .map(|codec| tag_of(codec))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let with = |essence: &str, codecs: &[&str]| match codecs.is_empty() {
            true => essence.to_string(),
            false => format!("{essence}; codecs=\"{}\"", tags(codecs)),
        };
        let both: Vec<&str> = pictures.iter().chain(&sounds).copied().collect();
        let mut abilities = Vec::new();
        for essence in [known::MPEG_TS, known::MP4, known::MATROSKA] {
            abilities.push(Ability {
                from: "video/*".to_string(),
                to: essence.to_string(),
                limits: Vec::new(),
                options: None,
                seek: seek::BY_INPUT.to_string(),
                streaming: true,
                lossless: true,
                devices: vec![software.clone()],
                cost: Cost {
                    cpu: 0.05,
                    ratio: 1.0,
                    latency_ms: 600,
                },
            });
            abilities.push(Ability {
                from: "video/*".to_string(),
                to: with(essence, &both),
                limits: limits::WELL_KNOWN
                    .iter()
                    .map(|name| name.to_string())
                    .collect(),
                options: None,
                seek: seek::BY_INPUT.to_string(),
                streaming: true,
                lossless: false,
                devices: devices.clone(),
                cost: Cost {
                    cpu: 1.0,
                    ratio: 0.5,
                    latency_ms: 2000,
                },
            });
        }
        let alone = [(known::MP3, codec::MP3), (known::ADTS, codec::AAC)];
        for (essence, holds) in alone
            .into_iter()
            .filter(|(_, holds)| sounds.contains(holds))
        {
            for from in ["audio/*", "video/*"] {
                abilities.push(Ability {
                    from: from.to_string(),
                    to: with(essence, &[holds]),
                    limits: [
                        limits::MAX_RATE_KBPS,
                        limits::MAX_CHANNELS,
                        limits::MAX_SAMPLE_RATE,
                        limits::QUALITY,
                    ]
                    .map(str::to_string)
                    .to_vec(),
                    options: None,
                    seek: seek::BY_INPUT.to_string(),
                    streaming: true,
                    lossless: false,
                    devices: vec![software.clone()],
                    cost: Cost {
                        cpu: 0.2,
                        ratio: 0.5,
                        latency_ms: 1000,
                    },
                });
            }
        }
        abilities
    }

    /// The devices `process` may run on, in the order they are tried, the processor last.
    fn candidates_for(
        &self,
        found: &Found,
        process: &ProcessSpec,
        asked: Option<&str>,
    ) -> Result<Vec<String>, ProviderError> {
        let codec = encoded_video_codec(process).filter(|_| !arguments::blank(process));
        let usable: Vec<String> = match &codec {
            Some(codec) => found
                .devices
                .iter()
                .filter(|proven| {
                    proven.encodes.contains(codec) && !self.has_failed(&proven.hardware.id())
                })
                .map(|proven| proven.hardware.id())
                .collect(),
            None => Vec::new(),
        };
        let mut candidates = match asked {
            None => usable,
            Some(SOFTWARE) => Vec::new(),
            Some(id) if usable.iter().any(|have| have == id) => vec![id.to_string()],
            Some(id) => {
                return Err(error::bad_value(&format!(
                    "no device here is `{id}` for this conversion"
                )));
            }
        };
        candidates.push(SOFTWARE.to_string());
        Ok(candidates)
    }

    /// `conversion`, decoded on its device only where the libraries found that it decodes.
    #[cfg(feature = "library")]
    fn decoding_where_it_can(&self, mut conversion: library::Conversion) -> library::Conversion {
        if let library::Picture::Encoded(encoding) = &mut conversion.picture
            && let Some(device) = &mut encoding.device
        {
            let decodes = |kind: &String| {
                let found = self.steps.found();
                found.is_ok_and(|found| found.devices.iter().any(|device| device.kind == *kind))
            };
            device.decoder = device.decoder.take().filter(decodes);
        }
        conversion
    }

    /// Opens `process` on `on` (a device's id or `software`), beginning on the item's clock at `begins_at` when
    /// a conversion before it failed.
    fn open_on(
        self: &Arc<Inner>,
        found: &Found,
        mut process: ProcessSpec,
        on: &str,
        begins_at: Option<u64>,
        system: bool,
    ) -> Result<Object<dyn Session>, ProviderError> {
        if let Some(begins_at) = begins_at {
            process.starts_at_ms = Some(begins_at);
            process.keep_clock = Some(true);
        }
        let mut settings = self.settings.clone();
        settings.system = settings.system && system;
        settings.have = found
            .capabilities
            .encoders
            .iter()
            .map(|have| have.name.clone())
            .collect();
        settings.hardware = match on {
            SOFTWARE => None,
            id => Some(
                Hardware::of(id)
                    .ok_or_else(|| error::bad_value(&format!("`{id}` is not a device")))?,
            ),
        };
        let unsupported = |refusal: Refusal| error::unsupported(&refusal.to_string());
        let words = arguments(&process, &settings).map_err(unsupported)?;
        #[cfg(feature = "library")]
        let on_the_libraries = {
            let proven = settings.hardware.as_ref().is_none_or(|hardware| {
                let proven = found
                    .devices
                    .iter()
                    .find(|proven| proven.hardware == *hardware);
                proven.is_some_and(|proven| proven.on_the_libraries)
            });
            (proven && self.way != Way::Command)
                .then(|| library::Conversion::of(&process, &settings))
                .flatten()
                .filter(library::Conversion::can_be_made)
                .map(|conversion| self.decoding_where_it_can(conversion))
        };
        #[cfg(not(feature = "library"))]
        let on_the_libraries = None::<()>;
        if on_the_libraries.is_none() && !self.command_allowed() {
            return Err(error::unsupported(
                "FFmpeg's libraries cannot make this here; the `ffmpeg` program runs only when the host allows it \
                 (`command = true`)",
            ));
        }
        if on_the_libraries.is_none() {
            for encoder in encoders(&process, &settings).map_err(unsupported)? {
                if !self.has_encoder(found, encoder) {
                    return Err(error::unsupported(&format!(
                        "this FFmpeg has no `{encoder}` encoder"
                    )));
                }
            }
        }
        // Counted before anything starts, so two opens cannot both take the last place.
        let running = Running::take(&self.running, self.max_sessions, "this provider")?;
        let on_device = match settings.hardware {
            Some(_) => {
                let count = {
                    let mut counts = self
                        .on_device
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    Arc::clone(counts.entry(on.to_string()).or_default())
                };
                Some(Running::take(&count, self.bounds.get(on).copied(), on)?)
            }
            None => None,
        };
        let info = session_info(&output_info(&process), on);
        let held = (running, on_device);
        #[cfg(feature = "library")]
        if let Some(conversion) = on_the_libraries {
            // On a device it runs in the worker in every mode where there is one: a device's call that blocks for
            // good blocks the worker, which is ended, and not this process.
            let worker = match &self.way {
                Way::Worker(program) => Some(program),
                _ => self.worker.as_ref().filter(|_| held.1.is_some()),
            };
            let Some(program) = worker else {
                return in_process(conversion, info, held);
            };
            let mut command = Command::new(program);
            // SVT-AV1 says what it is doing on standard error unless told errors only.
            command.env("SVT_LOG", "1");
            command.args(conversion.words());
            return Ok(ProcessSession::spawn(command, info)?
                .failing_as(
                    i32::from(library::WENT_BACK_EXIT),
                    error::CLOCK_WENT_BACK.into(),
                )
                .holding(held)
                .into_object());
        }
        let mut command = Command::new(self.ffmpeg.program());
        command.args(words);
        Ok(ProcessSession::spawn(command, info)?
            .holding(held)
            .into_object())
    }
}

/// What a session says of its output.
fn session_info(output: &StreamInfo, on: &str) -> SessionInfo {
    let essence = match output.container.as_deref() {
        Some(container::MP4) if output.has_video == Some(false) => known::AUDIO_MP4,
        Some(container::MP4) => known::MP4,
        Some(container::MATROSKA) if output.has_video == Some(false) => known::AUDIO_MATROSKA,
        Some(container::MATROSKA) => known::MATROSKA,
        Some(container::MP3) => known::MP3,
        Some(container::ADTS) => known::ADTS,
        _ => known::MPEG_TS,
    };
    let codecs: Vec<String> = [&output.video_codec, &output.audio_codec]
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    let mut properties = Limits::new();
    let mut set = |name: &str, value: Option<u32>| {
        if let Some(value) = value {
            properties.set(name, u64::from(value));
        }
    };
    set(property::WIDTH, output.width);
    set(property::HEIGHT, output.height);
    set(property::RATE_KBPS, output.bitrate_kbps);
    set(property::FRAME_RATE, output.fps_milli);
    set(property::INTERLACED, output.interlaced.map(u32::from));
    SessionInfo {
        output: Media {
            format: Format::with_codecs(essence, &codecs).to_string(),
            properties,
        },
        device: Some(on.to_string()),
        again: None,
    }
}

/// A conversion on the libraries, on a thread of this process: they read one pipe and write another.
#[cfg(feature = "library")]
fn in_process(
    conversion: library::Conversion,
    info: SessionInfo,
    held: impl core::any::Any + Send,
) -> Result<Object<dyn Session>, ProviderError> {
    let work = move |input: std::io::PipeReader, output: std::io::PipeWriter| {
        steps::conversion::run(&conversion, input, output).map_err(|why| why.error(error::internal))
    };
    Ok(
        cibucan_kit::PipedSession::spawn_failing("FFmpeg's libraries", info, work)?
            .holding(held)
            .into_object(),
    )
}

impl ByteConverter for FfmpegConverter {
    fn needs(&self) -> Vec<cibucan::Need> {
        if !self.inner.command_allowed() {
            return Vec::new();
        }
        vec![cibucan::Need {
            kind: cibucan::model::need::PROGRAM.to_string(),
            name: self.inner.ffmpeg.program().to_string(),
            amount: None,
            met: true,
        }]
    }

    fn abilities(&self) -> Result<Abilities, ProviderError> {
        // Found first: proving the devices is what fills the failures.
        let found = self.inner.found();
        let failed = self
            .inner
            .failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        Ok(match found {
            Ok(found) => Abilities {
                engine: found.capabilities.engine.clone(),
                abilities: self.inner.abilities_of(&found),
                failed,
                why: None,
            },
            Err(why) => Abilities {
                engine: "FFmpeg".to_string(),
                abilities: Vec::new(),
                failed,
                why: Some(why),
            },
        })
    }

    fn open(&self, spec: Spec) -> Result<Object<dyn Session>, ProviderError> {
        let found = self.inner.found().map_err(|why| error::not_found(&why))?;
        let abilities = self.inner.abilities_of(&found);
        let ability = ability_for(&abilities, &spec).ok_or_else(|| {
            error::unsupported(&format!(
                "FFmpeg here makes no `{}` of `{}`",
                spec.to, spec.from
            ))
        })?;
        check_limits(ability, &spec)?;
        if spec.range.is_some() {
            return Err(error::unsupported(
                "FFmpeg begins where its input does: give the input from the time, with `starts_at_ms`",
            ));
        }
        if !spec.options.is_empty() {
            return Err(error::bad_value("FFmpeg takes no options"));
        }
        let process = ProcessSpec::of(&spec).map_err(|why| error::unsupported(&why))?;
        let candidates = self
            .inner
            .candidates_for(&found, &process, spec.device.as_deref())?;
        let system = spec.device.as_deref() != Some(SOFTWARE);
        if candidates.len() == 1 {
            return self.inner.open_on(&found, process, SOFTWARE, None, system);
        }
        let input_again = spec.stream.as_ref().and_then(|stream| stream.input_again) == Some(true);
        let output = Format::parse(&spec.to)
            .map(|to| to.essence().to_string())
            .unwrap_or_default();
        let inner = Arc::clone(&self.inner);
        // The processor after a device is FFmpeg's own code: the system's encoder is one of the devices.
        let open = move |on: &str, begins_at: Option<u64>| {
            let system = system && on != SOFTWARE;
            inner.open_on(&found, process.clone(), on, begins_at, system)
        };
        let told = Arc::clone(&self.inner);
        let failed = move |on: &str, why: &str| {
            if on != SOFTWARE {
                told.failed(on, "convert", why);
            }
        };
        let session = Fallback::open(
            candidates,
            &output,
            input_again,
            Box::new(open),
            Box::new(failed),
        )?;
        Ok(match self.inner.quiet {
            Some(quiet) => session.quiet_for(quiet),
            None => session,
        }
        .into_object())
    }

    fn notices(&self) -> Result<Vec<Notice>, ProviderError> {
        match self.inner.found() {
            Ok(found) => Ok(found.capabilities.notices.unwrap_or_default()),
            Err(_) => Ok(Vec::new()),
        }
    }
}

#[cfg(test)]
mod tests;

/// The FFmpeg engine as a step of the core's kind: its steps on the libraries, and its byte sessions through the
/// kit's adapter. The steps' edges are named for what they do (`split`, `decode`, `encode.<encoder>`…); the byte
/// sessions' are `ability<N>`.
#[derive(Debug, Provider)]
#[provider(Step, crate = ::cibucan::guatiao, config = FfmpegConfig, id = "cibucan_ffmpeg", name = "FFmpeg")]
pub struct FfmpegStep {
    bytes: ByteStep<FfmpegConverter>,
    #[cfg(feature = "library")]
    steps: Arc<steps::Library>,
}

impl FfmpegStep {
    /// The step of a converter with this configuration.
    pub fn new(config: FfmpegConfig) -> FfmpegStep {
        FfmpegStep::of(FfmpegConverter::new(config))
    }

    fn of(converter: FfmpegConverter) -> FfmpegStep {
        FfmpegStep {
            #[cfg(feature = "library")]
            steps: Arc::clone(&converter.inner.steps),
            bytes: ByteStep::new(converter),
        }
    }

    /// The converter under it.
    pub fn converter(&self) -> &FfmpegConverter {
        self.bytes.converter()
    }

    /// The steps on the libraries: what this build and machine were found to have.
    #[cfg(feature = "library")]
    pub fn library(&self) -> &steps::Library {
        &self.steps
    }

    /// Whether the steps on the libraries are offered: with the libraries, unless the host asked for the command.
    #[cfg(feature = "library")]
    fn offers_steps(&self) -> bool {
        matches!(self.converter().inner.way, Way::Library | Way::Worker(_))
    }
}

impl TryFrom<FfmpegConfig> for FfmpegStep {
    type Error = ProviderError;

    fn try_from(config: FfmpegConfig) -> Result<FfmpegStep, ProviderError> {
        Ok(FfmpegStep::of(FfmpegConverter::try_from(config)?))
    }
}

/// Whether `open` is of the byte sessions' edges.
fn of_bytes(open: &cibucan::Open) -> bool {
    open.edges.iter().all(|edge| edge.starts_with("ability"))
}

impl Step for FfmpegStep {
    fn edges(&self) -> Result<cibucan::Edges, ProviderError> {
        #[allow(unused_mut)]
        let mut edges = self.bytes.edges()?;
        #[cfg(feature = "library")]
        if self.offers_steps() {
            let found = self.steps.edges()?;
            edges.edges.extend(found.edges);
            if edges.why.is_none() {
                edges.why = found.why;
            }
        }
        Ok(edges)
    }

    fn open(
        &self,
        open: cibucan::Open,
        signal: Object<dyn cibucan::Signal>,
    ) -> Result<Object<dyn cibucan::Run>, ProviderError> {
        if of_bytes(&open) {
            return self.bytes.open(open, signal);
        }
        #[cfg(feature = "library")]
        if self.offers_steps() {
            let wake: steps::Wake = Arc::new(move || signal.wake());
            // A whole chain runs in the worker in mode `worker`, and in mode `library` when a device is in it: a
            // device's call that blocks for good blocks the worker, which is ended, and not this process.
            let inner = &self.converter().inner;
            let worker = match &inner.way {
                Way::Worker(program) => Some(program),
                Way::Library if steps::on_a_device(&open.edges) => inner.worker.as_ref(),
                _ => None,
            };
            if let Some(program) = worker
                && steps::whole(&open)
            {
                let flow = steps::WorkerFlow::start(program, &open, wake)?;
                return Ok(cibucan::into_run(flow));
            }
            return self.steps.open(&open, wake);
        }
        Err(error::unsupported(&format!(
            "FFmpeg here has no edge {:?}",
            open.edges
        )))
    }

    fn notices(&self) -> Result<Vec<Notice>, ProviderError> {
        self.bytes.notices()
    }
}
