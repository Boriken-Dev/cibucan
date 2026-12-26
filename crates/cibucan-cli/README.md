# cibucan-cli

`cibucan`, cibucan on the command line. It loads the engines beside it, plans the cheapest way from a file to the type
asked through them, and runs it.

```text
cibucan engines
cibucan ways film.mkv
cibucan convert film.mkv film.ts --from 1:30 --limit max_height=720
cibucan convert talk.mp4 talk.mp3 --engine ../engines/libcibucan_ffmpeg_plugin.so --imports-on-path
```

- **Engines** are plugin libraries beside the program whose names begin with `cibucan` (`cibucan_ffmpeg_plugin.dll`,
  `libcibucan_ffmpeg_plugin.so`), and those named with `--engine`. None is built in unless a feature asks for it:
  `--features ffmpeg` builds the FFmpeg engine in. A plugin's own imports are looked for beside it and beside the
  program; `--imports-on-path` looks on `PATH` as well (FFmpeg's libraries installed elsewhere, say).
- **Types** are MIME types, read from a file's name (`.mkv`, `.mp4`, `.ts`, `.mp3`, `.jpg`...) or its first bytes;
  `--input-type` and `--to` say them when a name does not.
- **`convert`** writes beside the target under a hidden name and renames it when the conversion finished; it never
  writes over a file without `--force`. `--from TIME` begins a Matroska or MP4 file at the last place a decoder can
  begin at, at or before the time (seconds, `M:S` or `H:M:S`); an MP4 whose `moov` comes last is read from its
  beginning the same way, since a stream cannot be read until its tables come. `--limit NAME=VALUE` is a limit the
  output holds (`max_height`, `max_rate_kbps`, `max_channels`...). `--device ID` keeps to that device's edges;
  `--device software` to none. Progress is shown on standard error when it is a terminal.
- **Exit codes**: 0 done; 1 the conversion, a read or a write failed; 2 what was asked is not understood (also a
  mistaken argument); 3 no way through the engines loaded; 4 the target is there and `--force` was not given. Each
  failure is said in words on standard error.

Licensed under the MPL-2.0.
