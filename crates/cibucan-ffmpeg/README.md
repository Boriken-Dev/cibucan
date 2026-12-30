# cibucan-ffmpeg

[![Version](https://img.shields.io/badge/version-planned-lightgrey.svg)](https://github.com/Boriken-Dev/cibucan/blob/main/CHANGELOG.md#unreleased)
[![Rust version](https://img.shields.io/badge/rust-1.89%2B-blue.svg)](https://github.com/Boriken-Dev/cibucan/blob/main/Cargo.toml)
[![License: MPL-2.0](https://img.shields.io/badge/license-MPL--2.0-blue.svg)](https://github.com/Boriken-Dev/cibucan/blob/main/LICENSE)
[![CI](https://img.shields.io/github/actions/workflow/status/Boriken-Dev/cibucan/test.yml)](https://github.com/Boriken-Dev/cibucan/actions/workflows/test.yml)

A converter engine on FFmpeg, for the `cibucan_converter` kind of [`cibucan`](https://github.com/Boriken-Dev/cibucan/tree/main/crates/cibucan): streams of
picture and sound repackaged or converted, on FFmpeg's libraries or by its `ffmpeg` program, on hardware where a
device proves it can. It is the provider `cibucan_ffmpeg`, loaded from `plugin/`, and an ordinary Rust library.

There is no GStreamer engine here, nor one planned in this crate: GStreamer would be an engine of its own beside
this one, behind the same kind.

## Features

- **Three ways to run a conversion**: `worker`, FFmpeg's libraries in a program of their own started for each
  conversion, so a decoder that crashes on a damaged stream ends that conversion alone; `library`, a thread of the
  host; `command`, one `ffmpeg` process. Not said, it is the worker where its program is found, else the
  libraries in the host, else nothing. **The `ffmpeg` program runs only when the host asks** (`mode = "command"`, or
  `command = true` beside another mode); then what the libraries do not make here (a device they did not prove, sound
  resampled, a constant quality) is the command's. Without it such a conversion is refused.
- **A step of the core**: `FfmpegStep` offers the engine as the core's `cibucan_converter` through the kit's
  `ByteStep`, an edge per ability, with a `program` need when the command is allowed.
- **Abilities**: a transport stream, fragmented MP4 and Matroska, repackaged losslessly or converted, and sound
  alone as MP3 or ADTS; pictures to H.264, H.265, AV1 or MPEG-2 and sound to AAC, AC-3, E-AC-3, MP2, MP3 or Opus, as
  far as the build has the encoders. Every well-known limit is held: `max_width`, `max_height`, `max_edge`,
  `max_frame_rate`, `max_rate_kbps` (with a buffer of twice the rate; a new rate is a new session), `max_channels`,
  `max_sample_rate` and `quality` (a constant rate factor on the processor's encoders).
- **Hardware**: NVIDIA (NVDEC and NVENC through CUDA), Intel Quick Sync, VA-API, VideoToolbox, Media Foundation and
  MediaCodec. A device is offered only once it has encoded test pictures for each codec; what fails is in
  `Abilities::failed` with FFmpeg's words. On the libraries a device decodes and encodes, the pictures filtered in
  memory between, and the conversion runs in the worker wherever there is one, so a driver that blocks for good
  blocks no host. By the command, with CUDA, Quick Sync, VA-API and VideoToolbox, frames stay on the device from
  the decoder through the filters to the encoder. Pictures encoded are made 8-bit 4:2:0.
  A device full (its `at_once`), failing part of the way or silent for `quiet_ms` gives way to the next, then to the processor, from the
  same time (through `cibucan-kit`'s `Fallback`). On the libraries, the system's own encoders and decoders
  (MediaCodec, VideoToolbox, Media Foundation, NVENC and NVDEC, Quick Sync) are tried before FFmpeg's.
- **The item's clock**: with `keep_clock` and `starts_at_ms`, the output is stamped on the item's clock whatever
  the input's own times are, in any container, and its pictures a decoder can begin at are the first of every two
  seconds of that clock. With `keep_clock` alone the input's own times are kept (transport stream and fragmented
  MP4), and on the libraries a clock that goes back ends the conversion with a status of its own (below). In
  `command` mode, sound that lies ahead of the first picture makes it late by as much, a frame or two.
- **Pictures as they are shown**: an encoded picture is upright, and scaled in the shape it is shown in; one handed
  on keeps its marks. A size that changes in the stream goes on in a transport stream; an MP4, which said its size
  once, ends in words.
- **Tracks**: a picture and a sound track by number, or every sound track in a transport stream; sound mixed down
  to stereo by ITU-R BS.775.
- **Subtitles read** (the steps): `split` gives one subtitle track alone (the option `text_track`), and `cues`
  turns it into screens, the whole of what shows from each time on: plain text with italics, or PNG pictures placed
  on a canvas. SubRip, ASS and SSA, `mov_text`, WebVTT, Blu-ray (PGS), DVD and DVB, as far as the build decodes
  them. In mode `worker` a track is read out of its container in the worker, so a decoder that crashes on a damaged
  file fails that run alone; the run is otherwise the one the host's process gives. `command` has no way to do it.
- **A still** (the steps): `still.image/jpeg` gives one picture of a video as a JPEG, the first from a time on that is
  not blank, and stops reading there.
- **A live input starts soon**: an input not said to be all there (`StreamSpec::whole`) is waited for no longer
  than it takes to know it. Its picture's decoder has 2 frame threads up to 1920x1088 and 8 above, never more than
  the machine has cores, since each one gives its picture one later; a sound decoder has one. The rate of its
  pictures is taken from 8 of them, not FFmpeg's 20, and by the command a transport stream is not looked at any
  longer once its tracks are known (`-scan_all_pmts 0`). A whole input's picture is decoded and encoded as before.
  The steps of a chain keep FFmpeg's own threads and look.
- **Pace**: a conversion runs as fast as it can and no faster than whoever reads it: an output nobody reads stops
  it.
- **Safe command lines**: arguments are a list, never a shell, and nothing of an item's name, path or text reaches
  them; a device id is checked to be a path or a number.
- **No FFmpeg**: the engine answers no ability, and says why.

The engine begins where its input does (`seek` is `by_input`): to begin at a time, the host gives the input from
there and says where with `starts_at_ms`.

## Installation

Built with the workspace. A host loads `cibucan-ffmpeg-plugin`, the `cdylib` in `plugin/`. The worker
`cibucan-ffmpeg-worker` is found beside it, in the folder above, or in the same two places of the running program (in
an Android package, as `libcibucan_ffmpeg_worker.so`).

| feature | default | what it adds |
| --- | --- | --- |
| `library` | yes | conversions on FFmpeg's libraries (`library::Conversion`, modes `worker` and `library`) and the worker |

With `library`, building needs `pkg-config`, `libclang-dev` and the development files of libavformat, libavcodec,
libavfilter and libavutil, and running needs those libraries. Without it (`--no-default-features`, also on the
plugin) there is the `ffmpeg` command alone.

## Quick start

```rust
use cibucan_media::ByteConverter;
use cibucan_ffmpeg::{FfmpegConfig, FfmpegConverter};

let engine = FfmpegConverter::new(FfmpegConfig {
    ffmpeg: "/nonexistent/ffmpeg".to_string(),
    mode: Some("command".to_string()),
    ..FfmpegConfig::default()
});
// With no FFmpeg there is nothing it can do, and it says why.
let abilities = engine.abilities().unwrap();
assert!(abilities.abilities.is_empty());
assert!(abilities.why.unwrap().contains("/nonexistent/ffmpeg"));
```

## API overview

| Item | Purpose |
| --- | --- |
| `FfmpegStep`, `FfmpegConverter`, `FfmpegConfig`, `DeviceBound` | the provider, the engine, its configuration, a device's bound |
| `media::ProcessSpec::of` | a contract `Spec` as this engine works on it, by FFmpeg's names |
| `arguments`, `encoders`, `output_info` | the command line for a conversion, the encoders it needs, what comes out |
| `Hardware`, `Api` | a device by id, and what each API says on a command line, with its proof |
| `Ffmpeg` | asking a build what it has, and proving a device |
| `library::Conversion` (feature `library`) | one conversion on the libraries, and the worker's words for it |

### A live input on its own clock

A host that keeps the input's clock and cuts the output into pieces sees a clock that went back by the error's status,
never its words. By then everything the session read from before the jump has been read from it, in a finished
container, and nothing from after it; end the piece there, and open a new session at the next key frame.

```rust
use cibucan::error::is_clock_went_back;
use cibucan::guatiao::library::ProviderError;
use cibucan_media::{Session, readiness};

/// Reads `session` to its end. `true`: the input's clock went back, and what follows needs a new session.
fn read_to_the_end(session: &mut dyn Session, out: &mut Vec<u8>) -> Result<bool, ProviderError> {
    let mut buffer = [0u8; 4096];
    loop {
        match session.poll(readiness::READABLE, 1000) {
            Ok(state) if state & readiness::READABLE != 0 => {
                let read = session.read(&mut buffer)?;
                out.extend_from_slice(&buffer[..read as usize]);
            }
            Ok(state) if state & readiness::ENDED != 0 => return Ok(false),
            Ok(_) => {}
            Err(why) if is_clock_went_back(&why) => return Ok(true),
            Err(why) => return Err(why),
        }
    }
}
```

### Configuration

| field | default | |
| --- | --- | --- |
| `ffmpeg` | `ffmpeg` | the program, a path or a name on `PATH` |
| `mode` | worker if found, else the libraries, else none | `worker`, `library` or `command` |
| `command` | `false` | whether the `ffmpeg` program may run beside the libraries' mode |
| `worker` | beside the running program | the worker's program |
| `hardware` | `automatic` | `automatic`, `off`, or one device's id (`cuda:0`, `vaapi:/dev/dri/renderD128`, `qsv:/dev/dri/renderD128`, `videotoolbox`, `mf`, `mediacodec`) |
| `devices` | none | `{ device, at_once }`: how many conversions a device runs at once |
| `max_sessions` | unbounded | conversions at once, in all |
| `preset` | `veryfast` | x264 and x265's speed for size |
| `audio_kbps` | 160 | the rate sound is encoded at |
| `sound_tracks` | `first` | `first` or `all`, when a spec does not say |
| `quiet_ms` | 30000 | how long a conversion on a device may neither take its input nor give anything before the next goes on |

## Development

```bash
cargo test -p cibucan-ffmpeg --no-default-features
```

The tests run a stand-in for the `ffmpeg` program, a binary of this crate. The tests on a real FFmpeg are in the
target `real_ffmpeg`, ignored unless asked for:

```text
CIBUCAN_TEST_FFMPEG=/usr/bin/ffmpeg cargo test -p cibucan-ffmpeg --test real_ffmpeg -- --ignored
```

## License

MPL-2.0. FFmpeg is not part of this crate; the engine states the licence of the build it finds in its notices.
