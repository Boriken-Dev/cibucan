//! Asking an `ffmpeg` build what it can do, and reading its answers.

use core::time::Duration;
use std::io;
use std::path::Path;
use std::process::Command;

use crate::hardware::Hardware;
use crate::media::{Codec, TranscodeDevice, TranscoderCapabilities, audio, video};

/// An encoder or decoder name ends in one of these when it runs on
/// hardware. The right-hand side is the acceleration method it needs, as
/// `ffmpeg -hwaccels` spells it where the two differ.
const HARDWARE_SUFFIXES: [(&str, &str); 9] = [
    ("_qsv", "qsv"),
    ("_vaapi", "vaapi"),
    ("_nvenc", "cuda"),
    ("_cuvid", "cuda"),
    ("_amf", "amf"),
    ("_videotoolbox", "videotoolbox"),
    ("_v4l2m2m", "v4l2m2m"),
    ("_vulkan", "vulkan"),
    ("_mf", "mediafoundation"),
];

/// The codecs the contract has a name for. Anything else is reported under the
/// name FFmpeg gives it.
const KNOWN_CODECS: [&str; 10] = [
    video::MPEG2,
    video::H264,
    video::HEVC,
    video::AV1,
    audio::AC3,
    audio::EAC3,
    audio::AC4,
    audio::AAC,
    audio::MP2,
    audio::OPUS,
];

/// How long the program may take to answer what it is asked of itself.
pub const QUESTION: Duration = Duration::from_secs(10);

/// How long it may take to try a device.
pub const TRIAL: Duration = Duration::from_secs(20);

/// One `ffmpeg` executable. Whatever is asked of it ends within [`QUESTION`] or [`TRIAL`]: a program that does not
/// is ended with what it started, and the error names what was asked.
#[derive(Debug, Clone)]
pub struct Ffmpeg {
    program: String,
}

impl Ffmpeg {
    /// The executable at `program`: a path, or a name looked up on `PATH`.
    pub fn new(program: &str) -> Ffmpeg {
        Ffmpeg {
            program: program.to_string(),
        }
    }

    /// The executable, as it was named.
    pub fn program(&self) -> &str {
        &self.program
    }

    /// The names of the encoders the build has (`libx264`, `aac`).
    pub fn encoder_names(&self) -> io::Result<Vec<String>> {
        let encoders = parse_codecs(&self.run(&["-encoders"], QUESTION)?);
        Ok(encoders.into_iter().map(|encoder| encoder.name).collect())
    }

    fn run(&self, arguments: &[&str], limit: Duration) -> io::Result<String> {
        let asked = || format!("{} -hide_banner {}", self.program, arguments.join(" "));
        let mut command = Command::new(&self.program);
        command.arg("-hide_banner").args(arguments);
        let output = cibucan_kit::output_within(command, limit).map_err(|failed| {
            let said = match failed.kind() {
                io::ErrorKind::TimedOut => format!("`{}` did not end: {failed}", asked()),
                _ => format!("`{}` could not be run: {failed}", self.program),
            };
            io::Error::new(failed.kind(), said)
        })?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "`{}` failed: {}",
                asked(),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// The first line of `ffmpeg -version`: the build's name and version.
    pub fn version(&self) -> io::Result<String> {
        let output = self.run(&["-version"], QUESTION)?;
        Ok(output.lines().next().unwrap_or_default().trim().to_string())
    }

    /// The hardware acceleration methods the build was compiled with.
    pub fn hwaccels(&self) -> io::Result<Vec<String>> {
        Ok(parse_hwaccels(&self.run(&["-hwaccels"], QUESTION)?))
    }

    /// Whether `encoder` encodes on `device`: a second of a test picture
    /// is encoded there. A build that lists an encoder says nothing about
    /// the machine it runs on, and a device node nothing about what the
    /// device can do. What went wrong is the answer when it does not.
    pub fn proves(&self, device: &Hardware, encoder: &str) -> Result<(), String> {
        let words = device.proof(encoder);
        let words: Vec<&str> = words.iter().skip(1).map(String::as_str).collect();
        self.run(&words, TRIAL)
            .map(|_| ())
            .map_err(|failed| failed.to_string())
    }

    /// Everything the build can do.
    pub fn capabilities(&self) -> io::Result<TranscoderCapabilities> {
        let said = self.run(&["-version"], QUESTION)?;
        let version = said.lines().next().unwrap_or_default().trim();
        // `ffmpeg version 7.1.1-1 Copyright ...`: the third word.
        let number = version.split_whitespace().nth(2).map(str::to_string);
        Ok(TranscoderCapabilities {
            engine: version.to_string(),
            hwaccels: self.hwaccels()?,
            encoders: parse_codecs(&self.run(&["-encoders"], QUESTION)?),
            decoders: parse_codecs(&self.run(&["-decoders"], QUESTION)?),
            notices: Some(vec![notice(number, license_of(&said).to_string())]),
        })
    }
}

/// The licence a build of FFmpeg is under, by how `ffmpeg -version` says
/// it was configured: what the libraries themselves answer for the same
/// switches.
pub fn license_of(version: &str) -> &'static str {
    let configured = version
        .lines()
        .find_map(|line| line.trim().strip_prefix("configuration:"))
        .unwrap_or_default();
    let with = |switch: &str| configured.split_whitespace().any(|word| word == switch);
    match (
        with("--enable-nonfree"),
        with("--enable-gpl"),
        with("--enable-version3"),
    ) {
        (true, _, _) => "nonfree and unredistributable",
        (_, true, true) => "GPL version 3 or later",
        (_, true, false) => "GPL version 2 or later",
        (_, false, true) => "LGPL version 3 or later",
        (_, false, false) => "LGPL version 2.1 or later",
    }
}

/// What is said of FFmpeg to whoever uses the host: its version and
/// the licence this build of it is under.
pub fn notice(version: Option<String>, license: String) -> cibucan_media::Notice {
    cibucan_media::Notice {
        component: "FFmpeg".to_string(),
        version,
        text: format!(
            "Streams are converted with FFmpeg (https://ffmpeg.org), as this machine has it \
             installed. FFmpeg is free software; this build of it is licensed under the {license}. \
             Its source code is available from https://ffmpeg.org/download.html and from whoever \
             packaged the build."
        ),
        license: Some(license),
    }
}

/// Reads the output of `ffmpeg -hwaccels`: a heading, then one method per
/// line.
pub fn parse_hwaccels(output: &str) -> Vec<String> {
    output
        .lines()
        .skip_while(|line| !line.trim_end().ends_with(':'))
        .skip(1)
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// Reads the output of `ffmpeg -encoders` or `ffmpeg -decoders`.
///
/// After a legend and a line of dashes, each line is six flag characters,
/// the implementation's name and a description that ends in
/// `(codec <name>)` when the implementation is not named after its codec.
/// Subtitle codecs are left out.
pub fn parse_codecs(output: &str) -> Vec<Codec> {
    output
        .lines()
        .skip_while(|line| !line.trim().starts_with("---"))
        .skip(1)
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let flags = words.next()?;
            let name = words.next()?;
            let media = match flags.chars().next()? {
                'V' => "video",
                'A' => "audio",
                _ => return None,
            };
            let named = line
                .rsplit_once("(codec ")
                .and_then(|(_, rest)| rest.strip_suffix(')'))
                .map(str::trim);
            let hardware = HARDWARE_SUFFIXES
                .iter()
                .find(|(suffix, _)| name.ends_with(suffix));
            // Without a `(codec ..)` note the implementation is named
            // after its codec, give or take a hardware suffix.
            let codec = named
                .or(hardware.map(|(suffix, _)| name.trim_end_matches(suffix)))
                .unwrap_or(name);
            Some(Codec {
                name: name.to_string(),
                media: media.to_string(),
                codec: KNOWN_CODECS
                    .contains(&codec)
                    .then(|| codec.to_string())
                    .or_else(|| named.map(str::to_string)),
                hwaccel: hardware.map(|(_, method)| method.to_string()),
            })
        })
        .collect()
}

/// The DRM render nodes under `dri`, as devices a transcoder could run on.
///
/// A render node is what VAAPI and Quick Sync open; `hwaccels` says which
/// of the two this FFmpeg build could use it for.
pub fn render_devices(dri: &Path, hwaccels: &[String]) -> Vec<TranscodeDevice> {
    let Ok(entries) = std::fs::read_dir(dri) else {
        return Vec::new();
    };
    let mut nodes: Vec<String> = entries
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with("renderD"))
        .collect();
    nodes.sort();
    nodes
        .into_iter()
        .map(|node| TranscodeDevice {
            id: dri.join(&node).to_string_lossy().into_owned(),
            name: format!("DRM render node {node}"),
            hwaccels: ["vaapi", "qsv"]
                .iter()
                .filter(|method| hwaccels.iter().any(|have| have == *method))
                .map(|method| method.to_string())
                .collect(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_builds_licence_is_what_it_was_configured_to_be() {
        let said = |switches: &str| {
            format!("ffmpeg version 7.1\nconfiguration: --prefix=/usr {switches}\n")
        };
        assert_eq!(license_of(&said("")), "LGPL version 2.1 or later");
        assert_eq!(
            license_of(&said("--enable-version3")),
            "LGPL version 3 or later"
        );
        assert_eq!(
            license_of(&said("--enable-gpl --enable-libx264")),
            "GPL version 2 or later"
        );
        assert_eq!(
            license_of(&said("--enable-gpl --enable-version3")),
            "GPL version 3 or later"
        );
        assert_eq!(
            license_of(&said("--enable-gpl --enable-nonfree")),
            "nonfree and unredistributable"
        );
        // A switch that only begins like one is not it.
        assert_eq!(
            license_of(&said("--enable-gplv")),
            "LGPL version 2.1 or later"
        );
        let stated = notice(
            Some("7.1".to_string()),
            license_of(&said("--enable-gpl")).to_string(),
        );
        assert_eq!(stated.component, "FFmpeg");
        assert_eq!(stated.license.as_deref(), Some("GPL version 2 or later"));
        assert!(
            stated
                .text
                .contains("licensed under the GPL version 2 or later")
        );
    }

    const HWACCELS: &str = "Hardware acceleration methods:\nvdpau\ncuda\nvaapi\nqsv\ndrm\n\n";

    const ENCODERS: &str = "\
Encoders:
 V..... = Video
 A..... = Audio
 S..... = Subtitle
 .F.... = Frame-level multithreading
 ..S... = Slice-level multithreading
 ...X.. = Codec is experimental
 ....B. = Supports draw_horiz_band
 .....D = Supports direct rendering method 1
 ------
 V....D libx264              libx264 H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10 (codec h264)
 V..... h264_nvenc           NVIDIA NVENC H.264 encoder (codec h264)
 V..... h264_qsv             H.264 / AVC (Intel Quick Sync Video acceleration) (codec h264)
 V....D hevc_vaapi           H.265/HEVC (VAAPI) (codec hevc)
 V.S... mpeg2video           MPEG-2 video
 V....D libsvtav1            SVT-AV1(Scalable Video Technology for AV1) encoder (codec av1)
 A....D aac                  AAC (Advanced Audio Coding)
 A....D ac3                  ATSC A/52A (AC-3)
 A....D libopus              libopus Opus (codec opus)
 A....D pcm_s16le            PCM signed 16-bit little-endian
 S..... ass                  ASS (Advanced SubStation Alpha) subtitle
";

    fn codec<'a>(codecs: &'a [Codec], name: &str) -> &'a Codec {
        codecs
            .iter()
            .find(|codec| codec.name == name)
            .unwrap_or_else(|| panic!("{name} was not listed"))
    }

    #[test]
    fn the_hwaccel_listing_is_one_method_per_line() {
        assert_eq!(
            parse_hwaccels(HWACCELS),
            ["vdpau", "cuda", "vaapi", "qsv", "drm"]
        );
        assert!(parse_hwaccels("").is_empty());
    }

    #[test]
    fn encoders_are_read_with_their_codec_and_their_hardware() {
        let encoders = parse_codecs(ENCODERS);
        assert_eq!(
            encoders.len(),
            10,
            "ten audio and video lines; the legend and subtitles are skipped"
        );

        let software = codec(&encoders, "libx264");
        assert_eq!(
            (
                software.media.as_str(),
                software.codec.as_deref(),
                software.hwaccel.as_deref()
            ),
            ("video", Some(video::H264), None)
        );
        let nvenc = codec(&encoders, "h264_nvenc");
        assert_eq!(
            (nvenc.codec.as_deref(), nvenc.hwaccel.as_deref()),
            (Some("h264"), Some("cuda"))
        );
        let qsv = codec(&encoders, "h264_qsv");
        assert_eq!(qsv.hwaccel.as_deref(), Some("qsv"));
        let vaapi = codec(&encoders, "hevc_vaapi");
        assert_eq!(
            (vaapi.codec.as_deref(), vaapi.hwaccel.as_deref()),
            (Some("hevc"), Some("vaapi"))
        );
    }

    #[test]
    fn an_implementation_with_no_codec_note_is_named_after_its_codec() {
        let encoders = parse_codecs(ENCODERS);
        assert_eq!(
            codec(&encoders, "mpeg2video").codec.as_deref(),
            Some(video::MPEG2)
        );
        assert_eq!(codec(&encoders, "ac3").codec.as_deref(), Some(audio::AC3));
        assert_eq!(
            codec(&encoders, "libopus").codec.as_deref(),
            Some(audio::OPUS)
        );
        // A codec this crate has no name for is not guessed at.
        assert_eq!(codec(&encoders, "pcm_s16le").codec, None);
        assert_eq!(codec(&encoders, "pcm_s16le").media, "audio");
    }

    #[test]
    fn an_executable_that_is_not_there_says_which_one() {
        let failed = Ffmpeg::new("/nonexistent/ffmpeg")
            .capabilities()
            .expect_err("there is no such program");
        assert!(
            failed
                .to_string()
                .contains("`/nonexistent/ffmpeg` could not be run"),
            "{failed}"
        );
    }

    #[test]
    fn render_nodes_are_offered_for_the_methods_the_build_has() {
        let dri = std::env::temp_dir().join(format!("cibucan-dri-{}", std::process::id()));
        std::fs::create_dir_all(&dri).expect("a scratch directory");
        for name in ["renderD129", "card0", "renderD128"] {
            std::fs::write(dri.join(name), b"").expect("a scratch file");
        }
        let devices = render_devices(&dri, &["vaapi".to_string(), "cuda".to_string()]);
        std::fs::remove_dir_all(&dri).expect("the scratch directory goes");

        let names: Vec<&str> = devices.iter().map(|device| device.name.as_str()).collect();
        assert_eq!(
            names,
            ["DRM render node renderD128", "DRM render node renderD129"]
        );
        assert_eq!(devices[0].hwaccels, ["vaapi"]);
        assert!(devices[0].id.ends_with("renderD128"));
        assert!(render_devices(Path::new("/nonexistent/dri"), &[]).is_empty());
    }
}
