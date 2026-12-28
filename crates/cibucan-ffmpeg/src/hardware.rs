//! Hardware a picture is decoded and encoded on, by the API FFmpeg reaches it through, and what each says on a
//! command line.
//!
//! A device id is the API and, where there can be more than one, which: `vaapi:/dev/dri/renderD128`, `cuda:0`,
//! `qsv:/dev/dri/renderD128`, `videotoolbox`, `mf`, `mediacodec`. With VA-API, CUDA (NVDEC and NVENC), Quick Sync
//! and VideoToolbox the frames stay on the device from the decoder through the filters to the encoder. Media
//! Foundation and MediaCodec encoders take frames from memory: decoding is the device's where it can be, filtering
//! the processor's.

use crate::arguments::{command_scaled, sides};
use crate::media::video;

/// How FFmpeg reaches a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Api {
    /// VA-API: an Intel or AMD graphics device on Linux.
    Vaapi,
    /// CUDA: NVDEC to decode, NVENC to encode, on an NVIDIA device.
    Cuda,
    /// Intel Quick Sync.
    Qsv,
    /// Apple's VideoToolbox.
    VideoToolbox,
    /// Windows' Media Foundation, decoding through Direct3D 11.
    MediaFoundation,
    /// Android's MediaCodec.
    MediaCodec,
}

/// Every API, in the order a device of each is preferred.
pub const APIS: [Api; 6] = [
    Api::Cuda,
    Api::Qsv,
    Api::Vaapi,
    Api::VideoToolbox,
    Api::MediaFoundation,
    Api::MediaCodec,
];

impl Api {
    /// Its name in a device id.
    pub fn name(self) -> &'static str {
        match self {
            Api::Vaapi => "vaapi",
            Api::Cuda => "cuda",
            Api::Qsv => "qsv",
            Api::VideoToolbox => "videotoolbox",
            Api::MediaFoundation => "mf",
            Api::MediaCodec => "mediacodec",
        }
    }

    /// The API a device id names.
    pub fn named(name: &str) -> Option<Api> {
        APIS.into_iter().find(|api| api.name() == name)
    }

    /// The method `ffmpeg -hwaccels` lists for it, which a build must have.
    pub fn hwaccel(self) -> &'static str {
        match self {
            Api::MediaFoundation => "d3d11va",
            other => other.name(),
        }
    }

    /// The API whose encoder FFmpeg names `encoder`, when it is a device's.
    #[cfg(feature = "library")]
    pub(crate) fn of_encoder(encoder: &str) -> Option<Api> {
        let (_, suffix) = encoder.rsplit_once('_')?;
        match suffix {
            "nvenc" => Some(Api::Cuda),
            other => Api::named(other),
        }
    }

    /// Its encoder of `codec`, by FFmpeg's name.
    pub fn encoder(self, codec: &str) -> Option<&'static str> {
        Some(match (self, codec) {
            (Api::Vaapi, video::H264) => "h264_vaapi",
            (Api::Vaapi, video::HEVC) => "hevc_vaapi",
            (Api::Vaapi, video::AV1) => "av1_vaapi",
            (Api::Vaapi, video::MPEG2) => "mpeg2_vaapi",
            (Api::Cuda, video::H264) => "h264_nvenc",
            (Api::Cuda, video::HEVC) => "hevc_nvenc",
            (Api::Cuda, video::AV1) => "av1_nvenc",
            (Api::Qsv, video::H264) => "h264_qsv",
            (Api::Qsv, video::HEVC) => "hevc_qsv",
            (Api::Qsv, video::AV1) => "av1_qsv",
            (Api::Qsv, video::MPEG2) => "mpeg2_qsv",
            (Api::VideoToolbox, video::H264) => "h264_videotoolbox",
            (Api::VideoToolbox, video::HEVC) => "hevc_videotoolbox",
            (Api::MediaFoundation, video::H264) => "h264_mf",
            (Api::MediaFoundation, video::HEVC) => "hevc_mf",
            (Api::MediaCodec, video::H264) => "h264_mediacodec",
            (Api::MediaCodec, video::HEVC) => "hevc_mediacodec",
            (Api::MediaCodec, video::AV1) => "av1_mediacodec",
            _ => return None,
        })
    }

    /// Whether frames stay on the device between the decoder, the filters and the encoder.
    pub fn keeps_frames(self) -> bool {
        matches!(self, Api::Vaapi | Api::Cuda | Api::Qsv | Api::VideoToolbox)
    }
}

/// Why `which` names no device here: a render node that is not there, or neither a node nor a number.
pub(crate) fn no_such_device(which: &str) -> Option<String> {
    if which.starts_with('/') {
        let absent = !std::path::Path::new(which).exists();
        return absent.then(|| format!("there is no render node `{which}` here"));
    }
    let number = which.parse::<u32>().is_ok();
    (!number).then(|| format!("`{which}` is neither a render node nor a device's number"))
}

/// One device.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Hardware {
    /// How it is reached.
    pub api: Api,
    /// Which one: a render node, an index; `None` where there is one.
    pub device: Option<String>,
}

/// The name a device is given on a command line, which no item text ever reaches.
const HANDLE: &str = "hw";

impl Hardware {
    /// The device an id names, as [`Hardware::id`] writes it.
    pub fn of(id: &str) -> Option<Hardware> {
        let (api, device) = match id.split_once(':') {
            Some((api, device)) => (api, Some(device.to_string())),
            None => (id, None),
        };
        let api = Api::named(api)?;
        let needs = matches!(api, Api::Vaapi | Api::Cuda | Api::Qsv);
        // A device is a path or a number: nothing a shell or FFmpeg's option syntax would read further.
        let plain = device.as_deref().is_none_or(|device| {
            !device.is_empty()
                && device
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "/_-.".contains(c))
        });
        (plain && needs == device.is_some()).then_some(Hardware { api, device })
    }

    /// Its id.
    pub fn id(&self) -> String {
        match &self.device {
            Some(device) => format!("{}:{device}", self.api.name()),
            None => self.api.name().to_string(),
        }
    }

    /// A name to show.
    pub fn name(&self) -> String {
        let api = match self.api {
            Api::Vaapi => "VA-API",
            Api::Cuda => "NVIDIA NVDEC/NVENC",
            Api::Qsv => "Intel Quick Sync",
            Api::VideoToolbox => "VideoToolbox",
            Api::MediaFoundation => "Media Foundation",
            Api::MediaCodec => "MediaCodec",
        };
        match &self.device {
            Some(device) => format!("{api} on {device}"),
            None => api.to_string(),
        }
    }

    /// How FFmpeg is told to open it, under a name of this provider's own.
    fn init(&self) -> String {
        let device = self.device.clone().unwrap_or_default();
        match self.api {
            Api::Vaapi => format!("vaapi={HANDLE}:{device}"),
            Api::Cuda => format!("cuda={HANDLE}:{device}"),
            Api::Qsv => format!("qsv={HANDLE}:hw_any,child_device={device}"),
            Api::VideoToolbox => format!("videotoolbox={HANDLE}"),
            Api::MediaFoundation => format!("d3d11va={HANDLE}"),
            Api::MediaCodec => format!("mediacodec={HANDLE}"),
        }
    }

    /// What sets it up and decodes on it, before the input.
    pub fn input_arguments(&self) -> Vec<String> {
        let mut words = vec!["-init_hw_device".to_string(), self.init()];
        words.extend(
            ["-hwaccel", self.api.hwaccel(), "-hwaccel_device", HANDLE].map(str::to_string),
        );
        if let Some(format) = self.surface() {
            words.extend(["-hwaccel_output_format", format].map(str::to_string));
        }
        words.extend(["-filter_hw_device", HANDLE].map(str::to_string));
        words
    }

    /// The pixel format of a frame on the device, where frames stay there.
    fn surface(&self) -> Option<&'static str> {
        Some(match self.api {
            Api::Vaapi => "vaapi",
            Api::Cuda => "cuda",
            Api::Qsv => "qsv",
            Api::VideoToolbox => "videotoolbox_vld",
            Api::MediaFoundation | Api::MediaCodec => return None,
        })
    }

    /// The filters a picture goes through: onto the device when it was decoded on the processor, deinterlaced when it
    /// says it is two fields, scaled within `width` and `height` to sides its encoders take, and made 8-bit 4:2:0, which
    /// every H.264 player decodes.
    pub fn filters(
        &self,
        deinterlace: bool,
        width: Option<u32>,
        height: Option<u32>,
    ) -> Vec<String> {
        let mut filters = Vec::new();
        // One API's encoders ask the same of a picture's sides, whatever the codec.
        let sides = sides(self.api.encoder(video::H264).unwrap_or_default());
        let (deinterlacer, scale) = match self.api {
            Api::Vaapi => ("deinterlace_vaapi=rate=frame:auto=1", "scale_vaapi"),
            Api::Cuda => ("bwdif_cuda=mode=send_frame:deint=interlaced", "scale_cuda"),
            // It has no option for it: the device is told of each picture whether it is two fields.
            Api::Qsv => ("deinterlace_qsv", "scale_qsv"),
            Api::VideoToolbox => ("yadif_videotoolbox=deint=interlaced", "scale_vt"),
            Api::MediaFoundation | Api::MediaCodec => {
                // Frames in memory: the processor's filters, ending in what the encoder takes.
                if deinterlace {
                    filters.push(crate::arguments::DEINTERLACE.to_string());
                }
                filters.extend(command_scaled("scale", width, height, sides, ""));
                filters.push("format=nv12".to_string());
                return filters;
            }
        };
        if let Some(surface) = self.surface() {
            filters.push(format!("format=nv12|{surface}"));
            filters.push("hwupload".to_string());
        }
        if deinterlace {
            filters.push(deinterlacer.to_string());
        }
        // Scaled to 8-bit 4:2:0 on the device whether or not the size changes.
        let mut fitted = command_scaled(scale, width, height, sides, "");
        if !fitted.iter().any(|step| step.starts_with(scale)) {
            fitted.push(scale.to_string());
        }
        let format = match self.api {
            Api::VideoToolbox => "",
            _ => "format=nv12",
        };
        if let Some(step) = fitted.iter_mut().find(|step| step.starts_with(scale))
            && !format.is_empty()
        {
            let separator = if step.contains('=') { ':' } else { '=' };
            *step = format!("{step}{separator}{format}");
        }
        filters.append(&mut fitted);
        filters
    }

    /// What the encoder is told beyond the rate: the system encoders take no software preset.
    pub fn encoder_arguments(&self) -> Vec<String> {
        match self.api {
            // Peak-constrained: under its default (`cbr`) a device's encoder skips pictures to keep the rate.
            Api::MediaFoundation => ["-hw_encoding", "1", "-rate_control", "pc_vbr"]
                .map(str::to_string)
                .to_vec(),
            Api::VideoToolbox => ["-realtime", "1"].map(str::to_string).to_vec(),
            Api::Cuda => ["-preset", "p4", "-tune", "ll"]
                .map(str::to_string)
                .to_vec(),
            _ => Vec::new(),
        }
    }

    /// The command that proves `encoder` works here: a second of a test picture encoded on the device and thrown
    /// away. A build that lists an encoder says nothing of the machine it runs on.
    pub fn proof(&self, encoder: &str) -> Vec<String> {
        let mut words: Vec<String> = ["-hide_banner", "-loglevel", "error", "-init_hw_device"]
            .map(str::to_string)
            .to_vec();
        words.push(self.init());
        words.extend(["-filter_hw_device", HANDLE].map(str::to_string));
        words.extend(
            [
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=320x240:r=25:d=1",
                "-frames:v",
                "25",
                "-vf",
            ]
            .map(str::to_string),
        );
        words.push(self.filters(false, None, None).join(","));
        words.extend(["-c:v", encoder].map(str::to_string));
        words.extend(self.encoder_arguments());
        words.extend(["-f", "null", "-"].map(str::to_string));
        words
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_id_is_its_api_and_which_and_nothing_else() {
        let node = Hardware::of("vaapi:/dev/dri/renderD128").expect("a device");
        assert_eq!(
            (node.api, node.device.as_deref()),
            (Api::Vaapi, Some("/dev/dri/renderD128"))
        );
        assert_eq!(node.id(), "vaapi:/dev/dri/renderD128");
        assert_eq!(
            Hardware::of("cuda:0").map(|cuda| cuda.id()),
            Some("cuda:0".to_string())
        );
        assert_eq!(
            Hardware::of("videotoolbox").map(|apple| apple.api),
            Some(Api::VideoToolbox)
        );
        // Which device a VA-API, CUDA or Quick Sync one is has to be said; for the others there is one.
        assert_eq!(Hardware::of("vaapi"), None);
        assert_eq!(Hardware::of("mf:1"), None);
        assert_eq!(Hardware::of("opencl:0"), None);
        // Nothing that would be read as more than a device reaches a command.
        assert_eq!(Hardware::of("cuda:0,child_device=x"), None);
        assert_eq!(Hardware::of("vaapi:/dev/dri/renderD128 -i x"), None);
        assert_eq!(Hardware::of("cuda:"), None);
    }

    #[test]
    fn frames_stay_on_the_devices_that_have_filters_and_are_made_8_bit_4_2_0() {
        let cuda = Hardware::of("cuda:0").expect("a device");
        assert_eq!(
            cuda.input_arguments().join(" "),
            "-init_hw_device cuda=hw:0 -hwaccel cuda -hwaccel_device hw -hwaccel_output_format cuda \
             -filter_hw_device hw"
        );
        assert_eq!(
            cuda.filters(true, None, Some(720)).join(","),
            "format=nv12|cuda,hwupload,bwdif_cuda=mode=send_frame:deint=interlaced,scale_cuda=w=-2:h='min(ih,720)':format=nv12"
        );
        let qsv = Hardware::of("qsv:/dev/dri/renderD128").expect("a device");
        assert!(qsv.input_arguments().join(" ").starts_with(
            "-init_hw_device qsv=hw:hw_any,child_device=/dev/dri/renderD128 -hwaccel qsv"
        ));
        assert_eq!(
            qsv.filters(false, None, None).join(","),
            "format=nv12|qsv,hwupload,scale_qsv=format=nv12"
        );
        let android = Hardware::of("mediacodec").expect("a device");
        assert_eq!(
            android.filters(false, None, None).join(","),
            "crop=w='trunc(iw/16)*16':h='trunc(ih/16)*16',format=nv12"
        );
        // Media Foundation takes frames from memory: the processor filters them.
        let windows = Hardware::of("mf").expect("a device");
        assert!(!windows.api.keeps_frames());
        assert_eq!(
            windows.filters(true, None, None).join(","),
            "bwdif=mode=send_frame:deint=interlaced,format=nv12"
        );
        assert!(
            !windows
                .input_arguments()
                .contains(&"-hwaccel_output_format".to_string())
        );
    }

    #[test]
    fn each_api_has_its_own_encoders_and_a_proof_that_reads_no_input() {
        assert_eq!(Api::Cuda.encoder(video::H264), Some("h264_nvenc"));
        assert_eq!(Api::VideoToolbox.encoder(video::AV1), None);
        assert_eq!(
            Api::MediaCodec.encoder(video::HEVC),
            Some("hevc_mediacodec")
        );
        let proof = Hardware::of("vaapi:/dev/dri/renderD128")
            .expect("a device")
            .proof("h264_vaapi")
            .join(" ");
        assert_eq!(
            proof,
            "-hide_banner -loglevel error -init_hw_device vaapi=hw:/dev/dri/renderD128 -filter_hw_device hw \
             -f lavfi -i testsrc2=s=320x240:r=25:d=1 -frames:v 25 -vf format=nv12|vaapi,hwupload,\
             scale_vaapi=format=nv12 -c:v h264_vaapi -f null -"
        );
        assert!(!proof.contains("pipe:"));
    }
}
