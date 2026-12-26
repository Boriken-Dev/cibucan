# cibucan-mf

[![Version](https://img.shields.io/badge/version-planned-lightgrey.svg)](https://github.com/Boriken-Dev/cibucan/blob/main/CHANGELOG.md#unreleased)
[![Rust version](https://img.shields.io/badge/rust-1.100%2B-blue.svg)](https://github.com/Boriken-Dev/cibucan/blob/main/Cargo.toml)
[![License: MPL-2.0](https://img.shields.io/badge/license-MPL--2.0-blue.svg)](https://github.com/Boriken-Dev/cibucan/blob/main/LICENSE)
[![CI](https://img.shields.io/github/actions/workflow/status/Boriken-Dev/cibucan/test.yml)](https://github.com/Boriken-Dev/cibucan/actions/workflows/test.yml)

A video decoder engine on Windows' own Media Foundation and Direct3D 11, for the `cibucan_converter` kind of
[`cibucan`](https://github.com/Boriken-Dev/cibucan/tree/main/crates/cibucan): packets of H.264, HEVC and AV1 to
pictures, decoded by the graphics driver, into memory or left on the device. It brings no codec and needs no library
beside Windows. It is the provider `cibucan_mf`, loaded from `plugin/`, and an ordinary Rust library.

## Features

- **Three edges**: `decode.hardware.d3d11` leaves each picture on the device, a `d3d11` surface of the run's own;
  `decode.hardware` copies it to memory; `decode.software` decodes on the processor. An edge is there only for the
  codecs a decoder was opened for on this machine, and `MfStep::decoders` says what was looked for and why something is
  not there.
- **NV12, and P010 where the stream has 10 bits.** H.264 is 8 bits; all are 4:2:0. Anything else is refused by name.
- **The driver's work is never confused with the processor's.** Media Foundation's decoders turn to the processor
  without a word when a driver does not take a stream. A hardware edge asks the driver itself for a decoder of each
  size it meets, and refuses what it does not make.
- **Nothing blocks the caller.** Every slot answers at once and the run's `Signal` tells of more; a thread of the run
  makes the system's calls, and sleeps on events alone. Four packets wait their turn, four pictures are ready ahead in
  memory, and on the device as many as `surfaces` are out at once.
- **What the stream states, and nothing more.** Size, visible part, matrix, range, primaries, transfer, a pixel's shape
  and interlacing are read from the stream's own headers, then from the packets' description. What neither states is
  absent. A change is told at the picture it begins with, a change of size with no picture lost.
- **Damage is survived.** A packet that cannot be read costs the pictures made from it: the run asks for a
  `media.key_frame`, goes on from the next packet a decoder can begin at, and marks the picture there `GAP`.

## Installation

```toml
[dependencies]
cibucan = { git = "https://github.com/Boriken-Dev/cibucan" }
cibucan-mf = { git = "https://github.com/Boriken-Dev/cibucan" }
```

It builds on every system. Off Windows it offers no edge and says that Media Foundation is a component of Windows. On
Windows, H.264 comes with the system; HEVC and AV1 with the video extensions of the Microsoft Store, which Windows
installs for each user.

## Quick start

```rust
use cibucan::Step;
use cibucan_mf::MfStep;

let step = MfStep::default();
for decoder in step.decoders() {
    match (&decoder.name, &decoder.why) {
        (Some(name), _) => println!("{} (hardware: {}): {name}", decoder.codec, decoder.hardware),
        (None, why) => println!("{} (hardware: {}): {why:?}", decoder.codec, decoder.hardware),
    }
}
let offered = step.edges().expect("answers");
assert!(!offered.edges.is_empty() || offered.why.is_some());
```

The edges are planned and run like any other step's: `cibucan::plan` and `cibucan::Chain`, or `Step::open` and a
`RunHandle` on the caller's own thread, as `examples/mf-decode-speed.rs` does.

## API overview

| Item | What |
| --- | --- |
| `MfStep` | the step: `Default`, or `TryFrom<MfConfig>` |
| `MfConfig` | how it is set up |
| `MfStep::decoders`, `Decoder` | what was looked for on this machine, found or not and why |
| `HARDWARE_D3D11`, `HARDWARE`, `SOFTWARE` | the names of the edges |

[`AGENTS.md`](https://github.com/Boriken-Dev/cibucan/blob/main/crates/cibucan-mf/AGENTS.md) is the API header, with
what a receiver of the pictures must know.

## Configuration

| field | default | what |
| --- | --- | --- |
| `device` | the first | the adapter to decode on, as `luid:` and 16 digits, the way a description of `d3d11` pictures names it |
| `surfaces` | 10 | the pictures of one run a receiver may hold at once on the device, 2 to 32: each is a texture |
| `low_latency` | `false` | each picture as soon as its order allows, at some cost in speed |

## Development

```bash
cargo test -p cibucan-mf
cargo run --release -p cibucan-mf --example mf-decode-speed
```

The tests make their streams while they run, with the system's encoders and by hand, and compare every picture with its
source. What a machine has no decoder or encoder for is named on the output (`-- --nocapture`) and not tried. The
example measures pictures a second and the time of each, by codec, size, content and edge.

## License

MPL-2.0. The `windows` crate is MIT or Apache-2.0. Media Foundation, its extensions and the drivers are the system's
and come with it.
