# cibucan-cli — API header

The program `cibucan` (`src/main.rs`, clap). No library: nothing here is called by other crates.

- `engines.rs`: `load(named)` loads every `{DLL_PREFIX}cibucan*{DLL_SUFFIX}` beside the program, then `--engine` paths,
  into one Guatiao `Registry` (import search `Library`, or `Path` with `--imports-on-path`), each `dyn Step` offer
  taken as its default instance, or built from an empty configuration when it builds instances; a library that does
  not load is listed, not fatal. Feature `ffmpeg` adds `FfmpegStep` built in. The steps are dropped before the
  registry.
- `convert.rs`: the input's flow is `cibucan_media::edges::described` of its type, with `type` set to the type when
  it is not a MIME type; the want is `bytes` of `type` exactly, with `core_limits` of the `--limit`s. `--device`
  filters edges by their `need::DEVICE` needs. The core's `plan`, then `Chain::of_plan` with a feed that reads
  64 KiB units (from `cibucan_kit::slice::open` with `--from`, or at 0 for an MP4 whose `moov` comes last, by
  `slice::moov_last`) and a drain that writes the partial file. Renamed
  only on `Ended::Finished` with every write done; removed otherwise.
- `types.rs`: endings and first bytes to MIME types.
- Exit codes are `Failure::{FAILED, ASKED, NO_WAY, THERE}` (1 to 4); clap's own mistakes exit 2.
- Test: `tests/cli.rs` copies the program with the two test plugins of an invented form into a folder of its own
  and runs it.
