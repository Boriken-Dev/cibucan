# Changelog

All notable changes to this project are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `cibucan`: the kind `cibucan_converter` (`abilities`, `open`, `notices`) and its session (`poll`, `read`,
  `write`, `end_input`, `info`, `close`, `again`); formats as MIME types with RFC 6381 codecs; open limits with
  well-known names, refused by name when nobody holds them; ranges on a time, unit or byte axis; the planner of
  every way a client can have an item; the contract suite and two mock engines (streams, pictures).
- `cibucan-kit`: process, thread and reader sessions; `Fallback` across devices from the same time; MPEG-TS
  and fragmented MP4 trackers; the two-second `Cutter`; Matroska sliced from a time (MP4 refused).
- `cibucan-ffmpeg`: the FFmpeg engine in worker, library and command modes; output stamped on the item's
  clock from `starts_at_ms` in every mode; hardware on NVIDIA, Quick Sync, VA-API, VideoToolbox, Media Foundation
  and MediaCodec, each device proved first and falling back to the next and the processor; track choice, stereo
  downmix by ITU-R BS.775, `max_rate_kbps` with a matching buffer.
