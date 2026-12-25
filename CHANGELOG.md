# Changelog

All notable changes to this project are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `cibucan`: flows of units with open forms. A `repr(C)` unit of up to four parts, given back exactly once; pools,
  lent memory and surfaces with a readiness poll or a fence; batches as `&mut [u8]` behind `Batch`. The step kind
  `cibucan_converter` (edges with limits, needs, cost, seek, streams and joins; `open` to a `Run` that is offered,
  pulled, polled, ended and cancelled), the pure planner of the cheapest chain, and the runner on threads with
  back-pressure and dropping the oldest for live flows. `testing`: queues, a pass-through step, pools, counting
  drains, a mock device, the step suite.
- `cibucan-media`: formats as MIME types with RFC 6381 codecs; open limits with well-known names, refused by name
  when nobody holds them; ranges on a time, unit or byte axis; picture and sound forms with typed views over a unit;
  the byte session kind `cibucan_media_session` and `ByteConverter`; abilities as the core's edges; the planner of
  every way a client can have an item, and `chain` through several engines; the contract suite and two mock engines.
- `cibucan-kit`: process, thread and reader sessions; `ByteStep`, a `ByteConverter` offered as the core's step;
  `Fallback` across devices from the same time; MPEG-TS and fragmented MP4 trackers; the two-second `Cutter`;
  Matroska sliced from a time (MP4 refused).
- `cibucan-pictures`: JPEG, PNG, WebP, GIF and BMP read, scaled and written as JPEG, PNG or WebP through the `image`
  crate, with a size limit, as one joined stage.
- `cibucan-text`: bytes to lines, lines split by key into outputs found while running, lines back to bytes.
- `cibucan-ffmpeg`: the FFmpeg engine (`FfmpegStep`) in worker, library and command modes, the `ffmpeg` program run
  only when the host allows it (`command`); output stamped on the item's
  clock from `starts_at_ms` in every mode; hardware on NVIDIA, Quick Sync, VA-API, VideoToolbox, Media Foundation
  and MediaCodec, each device proved first and falling back to the next and the processor; track choice, stereo
  downmix by ITU-R BS.775, `max_rate_kbps` with a matching buffer.
- `cibucan`: a unit's `order` (decode order beside `start`) and `detail` (bytes that change per unit, named by the
  flow's description); `share` gives another reference to the same buffers, and a plan's `tees` give one output to
  several stages by share or by copy.
- `cibucan-media`: `TimeBase`, `PacketDescription`, `PictureDetail`; pictures and sound say their time base, a
  picture its surface, sound its sample format. `Session::signal`, for sessions that tell when they are ready.
- `cibucan-kit`: sessions tell the pump when they are ready instead of being polled with a wait; a process session
  takes at most 64 KiB per write.
- `cibucan-ffmpeg`: FFmpeg as steps on its libraries (`steps`): split, decode in memory or on a proven device,
  download, filter pictures and sound, encode, join, run as one pipeline in the host's process or as a whole chain
  in one worker; offered by what the build and the machine proved at run time. Encoders chosen from what the build
  has, so an LGPL build works; stereo downmix on the libraries; the libraries' modes in process on every platform; a
  speed bench against the `ffmpeg` program.

### Changed

- `cibucan-media`: the session kind gained the `signal` slot, so its table's hash changed: an engine built before
  is refused at load.
