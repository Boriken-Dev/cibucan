# cibucan: contributor orientation

For an agent or a person changing this repository. Each crate's own `AGENTS.md` is its API header; this file says how
the repository fits together and how to work in it.

## Layout

| Path | What |
| --- | --- |
| `crates/cibucan/` | the contract: the kind, models, formats, limits, the planner, `testing` |
| `crates/cibucan-kit/` | sessions over processes and threads, fallback across devices, trackers, the 2 s cutter, slicing |
| `crates/cibucan-ffmpeg/` | the FFmpeg engine, its `plugin/` (one `providers!` line) and its worker and stand-in programs |
| `examples/` | a package of examples, built with the workspace |
| `tools/` | `sdk.lock` (the only toolchain pin), `build.py` and `build.cfg` |

## Rules that are easy to miss

- The contract names no engine and no single medium. The kind's name is in its attribute in `kinds.rs`; the crate
  prefix is `PREFIX`. A quality profile, a device id's syntax and FFmpeg's names stay in the FFmpeg crate.
- An engine depends on `cibucan` and `cibucan-kit` only.
- Guatiao is pinned by commit, and declares `links`: one build holds one revision.
- `include/cibucan.kinds.json` is generated: `CIBUCAN_WRITE_KINDS=1 cargo test -p cibucan --test
  description_is_current`. The kinds' hashes are pinned in `tests/contract.rs`; a change to a kind changes them.
- A command line is a list of words; nothing of an item's name, path or text reaches it.
- Every text file is LF. No binary is committed: fixtures are made by the tests.

## Build and test

```bash
python tools/build.py
cargo clippy --workspace --all-targets --no-default-features --features cibucan/testing -- -D warnings
cargo test --workspace --no-default-features --features cibucan/testing
```

With FFmpeg's development files, `--all-features` builds the libraries' mode as well; CI does both, and runs the
`real_ffmpeg` tests on Debian's FFmpeg.
