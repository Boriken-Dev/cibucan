# cibucan

[![Version](https://img.shields.io/badge/version-planned-lightgrey.svg)](https://github.com/Boriken-Dev/cibucan/blob/main/CHANGELOG.md#unreleased)
[![Rust version](https://img.shields.io/badge/rust-1.100%2B-blue.svg)](https://github.com/Boriken-Dev/cibucan/blob/main/Cargo.toml)
[![License: MPL-2.0](https://img.shields.io/badge/license-MPL--2.0-blue.svg)](https://github.com/Boriken-Dev/cibucan/blob/main/LICENSE)
[![CI](https://img.shields.io/github/actions/workflow/status/Boriken-Dev/cibucan/test.yml)](https://github.com/Boriken-Dev/cibucan/actions/workflows/test.yml)

cibucan is **a shared, neutral converter: a client says what it can play, each engine says what it can do on
this machine now, and a planner answers every way the client can have an item**, the original always among them. The
contract names no engine and no single medium; FFmpeg is one engine of streams, with hardware decoding and encoding
where a device proves it can.

## Features

- **[`cibucan`](https://github.com/Boriken-Dev/cibucan/tree/main/crates/cibucan)**: the Guatiao kind
  `cibucan_converter`, formats as MIME types, open limits, ranges, the planner, and a contract suite with two mock
  engines (streams, and pictures).
- **[`cibucan-kit`](https://github.com/Boriken-Dev/cibucan/tree/main/crates/cibucan-kit)**: a child
  process or a worker as a session, a conversion that falls back to the next device from the same time, MPEG-TS and
  fragmented MP4 followed and cut on a two-second clock, and a Matroska file read from a time.
- **[`cibucan-ffmpeg`](https://github.com/Boriken-Dev/cibucan/tree/main/crates/cibucan-ffmpeg)**: the
  FFmpeg engine, on its libraries or by its `ffmpeg` program, with NVIDIA, Quick Sync, VA-API, VideoToolbox, Media
  Foundation and MediaCodec.

There is no HTTP server, playlist or shared viewing here: those are a host's.

## Installation

```toml
[dependencies]
cibucan = { git = "https://github.com/Boriken-Dev/cibucan" }
cibucan-ffmpeg = { git = "https://github.com/Boriken-Dev/cibucan", default-features = false }
```

| Feature | Adds | Needed for |
| --- | --- | --- |
| `cibucan/testing` | the contract suite and mocks | testing an engine |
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
| `cibucan` | the contract and the planner |
| `cibucan-kit` | what engines and hosts share |
| `cibucan-ffmpeg` | the FFmpeg engine; `plugin/` is the library a host loads |
| `examples` | how a host uses it |

Each crate's `AGENTS.md` is its API header.

## Development

```bash
python tools/build.py
cargo test --workspace --no-default-features --features cibucan/testing
```

The FFmpeg engine's `library` feature needs the development files of libavformat, libavcodec, libavfilter and
libavutil, and libclang. Its tests on a real FFmpeg are ignored unless asked for:
`CIBUCAN_TEST_FFMPEG=/usr/bin/ffmpeg cargo test -p cibucan-ffmpeg --test real_ffmpeg -- --ignored`.

## License

MPL-2.0: see [LICENSE](https://github.com/Boriken-Dev/cibucan/blob/main/LICENSE).
