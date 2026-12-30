# cibucan: contributor orientation

For an agent or a person changing this repository. Each crate's own `AGENTS.md` is its API header; this file says how
the repository fits together and how to work in it.

## Layout

| Path | What |
| --- | --- |
| `crates/cibucan/` | the core: units, pools, batches, the kinds `Step`, `Run`, `Signal`, `Outlet` and `Receivers`, the planner, the runner, `testing` |
| `crates/cibucan-media/` | media on top of the core: formats, limits, typed views over a unit, the byte session kind, `plan` |
| `crates/cibucan-kit/` | sessions over processes and threads, fallback across devices, trackers, the 2 s cutter, slicing, `ByteStep` |
| `crates/cibucan-ffmpeg/` | the FFmpeg engine, its `plugin/` (one `providers!` line) and its worker and stand-in programs |
| `crates/cibucan-mf/` | the Media Foundation decoder engine for Windows, its `plugin/` and `examples/`; it builds elsewhere and says why it decodes nothing |
| `crates/cibucan-pictures/` | still pictures through the `image` crate, and its `plugin/` |
| `crates/cibucan-cli/` | the program `cibucan`: `ways`, `convert`, `engines`, over the plugin libraries beside it |
| `crates/cibucan-text/` | lines of text, split by a key into outputs found while running, and its `plugin/` |
| `crates/cibucan-hls/`, `crates/cibucan-dash/` | the outlets: playlists and manifests over an item's pieces, each with its `plugin/` |
| `crates/cibucan-chromecast/` | Google Cast devices as `Receivers`, and its `plugin/`; its tests run a scripted device on loopback and search nothing |
| `crates/cibucan-cast/` | the Cast v2 channel and messages the above speaks; knows no kind |
| `crates/cibucan-captions/` | CEA-608 and CEA-708 captions read out of a transport stream or its pictures as words; depends on nothing, the core included |
| `testing/plugins/` | plugin libraries the proofs load: an invented form known to two of them, a pass-through step |
| `testing/proofs/` | the proofs across plugin boundaries: invented form, allocations, endings, a mock device, the outlets and a real reader of them |
| `benches/` | the cost of a step across a plugin boundary; its `README.md` records the numbers |
| `examples/` | a package of examples, built with the workspace |
| `tools/` | `sdk.lock` (the only toolchain pin), `build.py` and `build.cfg` |

## Rules that are easy to miss

- The core names no medium, no file type and no engine; `tests/flows.rs` greps for such words. Media lives in
  `cibucan-media`; a quality profile, a device id's syntax and FFmpeg's names stay in the FFmpeg crate.
- `unsafe` lives only in `crates/cibucan/src/raw.rs` and, in `crates/cibucan-mf/src/mf/`, in the modules that call
  Windows, each block with its reason; a test in each crate holds that list.
- An engine depends on `cibucan`, and on `cibucan-media` and `cibucan-kit` when it works on media or bytes sessions.
- Guatiao is pinned by commit, and declares `links`: one build holds one revision.
- `include/*.kinds.json` are generated: `CIBUCAN_WRITE_KINDS=1 cargo test -p cibucan --test flows` and
  `CIBUCAN_WRITE_KINDS=1 cargo test -p cibucan-media --test description_is_current`. The kinds' hashes are pinned in
  `tests/flows.rs` and `tests/contract.rs`; a change to a kind changes them. The core's models are pinned in
  `crates/cibucan/tests/models.json`, by `CIBUCAN_WRITE_MODELS=1` and the same command.
- The FFmpeg engine runs the `ffmpeg` program only when its host says so (`command = true` or `mode = "command"`).
- A command line is a list of words; nothing of an item's name, path or text reaches it.
- Every text file is LF. No binary is committed: fixtures are made by the tests.

## Build and test

```bash
python tools/build.py
cargo clippy --workspace --all-targets --no-default-features --features cibucan/testing,cibucan-media/testing -- -D warnings
cargo test --workspace --no-default-features --features cibucan/testing,cibucan-media/testing
```

With FFmpeg's development files, `--all-features` builds the libraries' mode as well; CI does both, and runs the
`real_ffmpeg` tests on Debian's FFmpeg.
