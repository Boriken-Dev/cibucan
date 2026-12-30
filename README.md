# cibucan

[![Version](https://img.shields.io/badge/version-planned-lightgrey.svg)](https://github.com/Boriken-Dev/cibucan/blob/main/CHANGELOG.md#unreleased)
[![Rust version](https://img.shields.io/badge/rust-1.89%2B-blue.svg)](https://github.com/Boriken-Dev/cibucan/blob/main/Cargo.toml)
[![License: MPL-2.0](https://img.shields.io/badge/license-MPL--2.0-blue.svg)](https://github.com/Boriken-Dev/cibucan/blob/main/LICENSE)
[![CI](https://img.shields.io/github/actions/workflow/status/Boriken-Dev/cibucan/test.yml)](https://github.com/Boriken-Dev/cibucan/actions/workflows/test.yml)

cibucan is **a shared, neutral converter: steps loaded from plugins say what they take and give, a planner finds
the cheapest chain, and a runner moves units through it on threads**, without allocating per unit. The core names no
medium and no engine; media, FFmpeg, pictures and text are crates on top of it.

## Features

- **[`cibucan`](https://github.com/Boriken-Dev/cibucan/tree/main/crates/cibucan)**: units of up to four parts in
  pools, batches across a plugin boundary, the Guatiao kind `cibucan_converter` (a step's edges and its run), the
  pure planner and the runner with back-pressure. Forms are open names; `bytes` is one of them.
- **[`cibucan-media`](https://github.com/Boriken-Dev/cibucan/tree/main/crates/cibucan-media)**: formats as MIME
  types, open limits, ranges, picture and sound forms with typed views, the byte session engines of whole streams
  implement, the planner of every way a client can have an item, and a contract suite with two mock engines.
- **[`cibucan-pictures`](https://github.com/Boriken-Dev/cibucan/tree/main/crates/cibucan-pictures)** and
  **[`cibucan-text`](https://github.com/Boriken-Dev/cibucan/tree/main/crates/cibucan-text)**: two small engines.
- **[`cibucan-hls`](https://github.com/Boriken-Dev/cibucan/tree/main/crates/cibucan-hls)** and **[`cibucan-dash`](https://github.com/Boriken-Dev/cibucan/tree/main/crates/cibucan-dash)**: outlets that write an item's
  playlists and manifest, whole or live, and say what each name below its address is.
- **[`cibucan-chromecast`](https://github.com/Boriken-Dev/cibucan/tree/main/crates/cibucan-chromecast)**: Google Cast
  devices found, handed an address to play and controlled, over
  **[`cibucan-cast`](https://github.com/Boriken-Dev/cibucan/tree/main/crates/cibucan-cast)**, the Cast v2 protocol by
  itself.
- **[`cibucan-kit`](https://github.com/Boriken-Dev/cibucan/tree/main/crates/cibucan-kit)**: a child
  process or a worker as a session, a conversion that falls back to the next device from the same time, MPEG-TS and
  fragmented MP4 followed and cut on a two-second clock, and a Matroska file read from a time.
- **[`cibucan-ffmpeg`](https://github.com/Boriken-Dev/cibucan/tree/main/crates/cibucan-ffmpeg)**: the
  FFmpeg engine, on its libraries or by its `ffmpeg` program, with NVIDIA, Quick Sync, VA-API, VideoToolbox, Media
  Foundation and MediaCodec.
- **[`cibucan-mf`](https://github.com/Boriken-Dev/cibucan/tree/main/crates/cibucan-mf)**: H.264, HEVC and AV1 decoded
  by Windows' Media Foundation, through the graphics driver to memory or to a Direct3D 11 surface.
- **[`cibucan-cli`](https://github.com/Boriken-Dev/cibucan/tree/main/crates/cibucan-cli)**: the program `cibucan`,
  which lists the engines beside it, the ways a file can be had, and converts one file into another.

There is no HTTP server or shared viewing here: those are a host's, which also makes and sends the pieces an
outlet names.

## Installation

```toml
[dependencies]
cibucan = { git = "https://github.com/Boriken-Dev/cibucan" }
cibucan-ffmpeg = { git = "https://github.com/Boriken-Dev/cibucan", default-features = false }
```

| Feature | Adds | Needed for |
| --- | --- | --- |
| `cibucan/testing` | queues, pools, counting drains, a mock device, the step suite | testing a step |
| `cibucan-media/testing` | the byte converter suite and mocks | testing a media engine |
| `cibucan-chromecast/mdns` | `mdns-sd` | finding Cast devices on the network |
| `cibucan-ffmpeg/library` (default) | `ffmpeg-next` | conversions on FFmpeg's libraries; their development files to build |

## Quick start

```bash
cargo run -p cibucan-examples --example from_a_time -- item.mkv 600000 /usr/bin/ffmpeg
```

From an item at ten minutes: the Matroska slice from the cluster there, the ways planned, the first conversion opened
with its output on the item's clock, and the pieces it is cut into on the two-second clock.

## API overview

| Crate | Purpose |
| --- | --- |
| `cibucan` | units, the step kind, the planner and the runner |
| `cibucan-media` | media forms, formats, limits and the media planner |
| `cibucan-kit` | what engines of byte sessions and hosts share |
| `cibucan-pictures`, `cibucan-text` | two engines, each with its `plugin/` |
| `cibucan-hls`, `cibucan-dash` | two outlets, each with its `plugin/` |
| `cibucan-chromecast` | Google Cast devices as receivers, with its `plugin/` |
| `cibucan-cast` | the Cast v2 channel and messages; a library by itself |
| `cibucan-captions` | the captions a broadcast carries inside its picture, as words; a library by itself |
| `cibucan-ffmpeg` | the FFmpeg engine; `plugin/` is the library a host loads |
| `cibucan-mf` | the Media Foundation decoder engine, for Windows, with its `plugin/` |
| `cibucan-cli` | the program `cibucan` |
| `examples` | how a host uses it |

Each crate's `AGENTS.md` is its API header.

## Development

```bash
python tools/build.py
cargo test --workspace --no-default-features --features cibucan/testing,cibucan-media/testing
```

Rust 1.89 is the oldest taken; the toolchain in `tools/sdk.lock` is the one tested.

The FFmpeg engine's `library` feature needs the development files of libavformat, libavcodec, libavfilter and
libavutil, and libclang. Its tests on a real FFmpeg are ignored unless asked for:
`CIBUCAN_TEST_FFMPEG=/usr/bin/ffmpeg cargo test -p cibucan-ffmpeg --test real_ffmpeg -- --ignored`.

## License

MPL-2.0: see [LICENSE](https://github.com/Boriken-Dev/cibucan/blob/main/LICENSE).
[CONTRIBUTING.md](https://github.com/Boriken-Dev/cibucan/blob/main/CONTRIBUTING.md) says what that asks of a change.
FFmpeg is not part of this repository: a build links the FFmpeg it is given, under that FFmpeg's own licence (LGPL or
GPL, by how it was built).
