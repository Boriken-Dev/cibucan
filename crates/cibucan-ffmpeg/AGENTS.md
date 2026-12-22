# cibucan-ffmpeg — API header

A `cibucan_converter` engine on FFmpeg. Provider `FfmpegStep` (the kit's `ByteStep` over `FfmpegConverter`), id
`cibucan_ffmpeg`, name `FFmpeg`, config `FfmpegConfig`; `plugin/` is its cdylib. Feature `library` (default):
conversions on FFmpeg's libraries through `ffmpeg-next` 8, the module `library` and the bin `cibucan-ffmpeg-worker`.
Without it, the `ffmpeg` command alone, when allowed. The `ffmpeg` program runs only when the host says so:
`mode = "command"`, or `command = true` beside the libraries' modes. Otherwise mode `none` answers no ability. The bin
`cibucan-ffmpeg-standin` is what the tests run in place of `ffmpeg`. `unsafe` is denied everywhere but
`src/raw.rs` (forbidden without the feature).

## Provider

```rust
pub struct FfmpegStep(ByteStep<FfmpegConverter>); // Provider of Step; new(config), converter(), TryFrom<FfmpegConfig>
pub struct FfmpegConverter;                       // impl ByteConverter; needs() names the program when allowed
impl FfmpegConverter {
    pub fn new(config: FfmpegConfig) -> Self;     // runs nothing; never fails
    pub fn mode(&self) -> &'static str;           // "worker" | "library" | "command" | "none"
    pub fn running(&self) -> u32;
    pub fn devices(&self) -> Vec<String>;         // ids of the devices that proved themselves
}
impl TryFrom<FfmpegConfig> for FfmpegConverter;   // checks hardware, devices, sound_tracks, mode
pub struct FfmpegConfig {
    ffmpeg: String = "ffmpeg", preset: String = "veryfast", audio_kbps: u32 = 160,
    sound_tracks: String = "first" /* | "all" */, max_sessions: Option<u32>,
    hardware: String = "automatic" /* | "off" | a device id */, devices: Vec<DeviceBound>,
    mode: Option<String> /* worker | library | command */, worker: Option<String>, command: bool = false,
}
pub struct DeviceBound { device: String, at_once: Option<u32> }
pub const SOFTWARE: &str = "software";
```

- `abilities()`: on first call asks the build (`-version`, `-hwaccels`, `-encoders`, `-decoders`, or the libraries
  when there is no program) and proves each candidate device with a second of a test picture per codec; failures go
  to `Abilities::failed` and are kept. No FFmpeg: no ability, `why` says so; `open` is `not found`.
- Abilities: `video/*` to `video/mp2t`, `video/mp4`, `video/x-matroska`, lossless and converting (every well-known
  limit), and sound alone to `audio/mpeg` and `audio/aac`. `seek` is `by_input`: a `Spec::range` is refused; give
  the input from the time and say where with `StreamSpec::starts_at_ms`.
- `open`: a converted picture runs on the asked device, else on each proven device for its codec in turn, then the
  processor, through `cibucan_kit::Fallback`; a device at its `at_once` is passed over; a device that fails
  is not offered again. `Spec::device = "software"` keeps it off devices and off the system codecs.
- Device ids: `cuda:N`, `vaapi:<render node>`, `qsv:<render node or adapter>`, `videotoolbox`, `mf`, `mediacodec`.

## Functions

- `media::ProcessSpec::of(&Spec) -> Result<ProcessSpec, String>`; `media::container_of(&Format)`.
- `arguments(&ProcessSpec, &Settings) -> Result<Vec<String>, Refusal>`: the `ffmpeg` words, reading `pipe:0` and
  writing `pipe:1`. `encoders(..)`, `encoded_video_codec(..)`, `output_info(..)`, `Keyframes`, `Settings`, `Refusal`.
- `Hardware::of(id)`, `id()`, `name()`, `input_arguments()`, `filters(deinterlace, width, height)`,
  `encoder_arguments()`, `proof(encoder)`; `Api::{name, named, hwaccel, encoder, keeps_frames}`, `APIS`.
- `Ffmpeg::new(program)`, `program()`, `version()`, `hwaccels()`, `encoder_names()`, `capabilities()`,
  `proves(&Hardware, encoder) -> Result<(), String>`; `parse_codecs`, `parse_hwaccels`, `render_devices`, `license_of`.
- `library::Conversion::{of, can_be_made, encoders, words, from_words, run}`, `library::Tracks`, `library::work`,
  `library::capabilities`, `library::say`, `WORKER`, `PACKED_WORKER` (feature `library`).

## Gotchas

- With `keep_clock` and `starts_at_ms` the command gets `-output_ts_offset` and no `-copyts`: FFmpeg counts the input
  from its first frame, so any input container comes out on the item's clock. With `keep_clock` alone the input's
  times are kept (`-copyts`), in a transport stream or fragmented MP4 only (`Refusal::Clock` otherwise).
- `max_rate_kbps` is the whole output's: the picture gets it less `audio_kbps` (at least 200), with a buffer twice
  that. Changing it means a new session.
- Sound mixed down, held to fewer channels or a lower rate, and a constant `quality`, are always the command's,
  and refused when the command is not allowed.
- Tests on a real FFmpeg: `CIBUCAN_TEST_FFMPEG=/usr/bin/ffmpeg cargo test -p cibucan-ffmpeg --test
  real_ffmpeg -- --ignored` (needs `ffprobe` beside it).
