# Changelog

All notable changes to this project are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `cibucan`: receiver kinds for finding devices, controlling playback by address, and watching device and
  playback changes, with a clock-driven mock and contract suite. An item can be loaded paused and carry the host's
  id for it, and a live window says whether its beginning moves.
- `cibucan-chromecast`: Google Cast devices as receivers, with its plugin: found over multicast DNS (feature `mdns`)
  or added by address, and controlled through the default media receiver. AAC is listed with two channels at most.
- `cibucan-cast`: the Cast v2 channel and its messages, without an async runtime.
- `cibucan`: a host can say how long the piece being made will be (`Making::length_ms`) and how long those
  after it (`Pieces::ahead_ms`). Both are optional, and an outlet that is told neither lists what it did.
- `cibucan-dash`: a live item in parts whose host says those lengths is listed from its first part on: a
  `SegmentTimeline` with the piece being made at the length it will have, and as many after it as the host
  names. `minimumUpdatePeriod` is then half of what is named past the next piece, and never under a part.
- `cibucan-media`: `StreamSpec::clock_keyframes` asks for keyframes at the first picture of every two seconds of the
  kept clock whatever codec the input's picture is in, and `SessionInfo::clock_keyframes` says that they are there. Both
  are optional: not asked, a picture encoded in the codec it is in keeps the input's keyframes, as before.
- `cibucan-ffmpeg`: does so on the libraries, in the worker and by the command (`media::ProcessSpec::clock_keyframes`).
- `cibucan-ffmpeg`: `video/*` and `audio/*` as `Spec::from`, for an input whose container is not known: FFmpeg finds
  it out, on the libraries and by the command.
- `cibucan-media`: `StreamSpec::keep_size`, which holds every picture to the size of the first, in a transport stream
  too; off unless asked.
- `cibucan-kit`: `slice::between`, a stretch of a Matroska or MP4 file as a stream, for what needs no more than that.
- `cibucan-kit`: `mpegts::shown_at`, the time of the frame a transport stream's packet starts, in 90 kHz ticks, and
  `mpegts::TsTracker::packet_size`.
- `cibucan-kit`: `fmp4::tracks` names H.265 and AV1 with their profile and level, as a manifest does, and any other
  codec by its sample entry; such a track's codec was `None`. An encrypted track's still is.
- `cibucan-kit`: `fmp4::fragment_of` of a fragment that holds nothing of the track is a fragment with no samples; it was
  `None`, as for a layout that is not known.
- `cibucan-ffmpeg`: `media::ProcessSpec` gained `keep_fields` and `keep_size`, `library::Conversion` `keep_size`.
- `cibucan`: a status of its own for a conversion that stopped because the input's clock went back where the output
  keeps it (`error::CLOCK_WENT_BACK`, `clock_went_back`, `is_clock_went_back`). FFmpeg's libraries answer it from a
  byte session, its step, a device and the worker, once everything read from before the jump is written and the
  container finished; a `Chain` gives its drains all of it before it ends. `cibucan-kit`:
  `ProcessSession::failing_as` and `PipedSession::spawn_failing` carry a status, and `Fallback` passes this one on
  without blaming the device.
- `cibucan-media`: `cues`, subtitles as what shows (form `text.cues`): a unit is the whole screen from its time on,
  plain text with italics or PNG pictures on a canvas. `PacketDescription` says a track's `title`, `forced`,
  `hearing_impaired` and `default`.
- `cibucan-ffmpeg`: the edge `cues` reads SubRip, ASS, SSA, `mov_text`, WebVTT, Blu-ray, DVD and DVB subtitles
  with FFmpeg's decoders, and the split option `text_track` gives one subtitle track alone. `steps::sample::cue_track`
  and `make_with` make such tracks for tests. In mode `worker` a chain `split`, `cues` runs in the worker program,
  its description and screens handed back in frames, so a decoder that crashes on a damaged file fails that run
  alone, with the status `internal`.
- `cibucan`: flows of units with open forms. A `repr(C)` unit of up to four parts, given back exactly once; pools,
  lent memory and surfaces with a readiness poll or a fence; batches as `&mut [u8]` behind `Batch`. The step kind
  `cibucan_converter` (edges with limits, needs, cost, seek, streams and joins; `open` to a `Run` that is offered,
  pulled, polled, ended and cancelled), the pure planner of the cheapest chain, and the runner on threads with
  back-pressure and dropping the oldest for live flows. `testing`: queues, a pass-through step, pools, counting
  drains, a mock device, the step suite.
- `cibucan`: the kinds `cibucan_outlet` and `cibucan_listing`, an item handed out in pieces asked for by name: the
  outlet writes the lists and says which piece a name is, the host makes and sends the pieces.
- `cibucan-hls`: an HLS outlet: media and master playlists of whole and live items, sound and WebVTT text beside the
  pictures, parts with preload hints, rendition reports, the blocking reload and the count of discontinuities that
  left a live playlist.
- `cibucan-dash`: a DASH outlet: static manifests of whole items and dynamic ones of live items, counted by number
  or as a timeline, pictures and sound apart in adaptation sets a language (a rendition holding both is left out,
  and an item whose pictures cannot be listed without it is refused), and pieces asked for while they are made.
- `cibucan-media`: `facts`, the names of what a rendition and its tracks say of themselves, and `outlets`, what
  outlets of media lists share. Among the facts, `whole_start`: the outlets say that pieces of pictures stand by
  themselves only where a host states it.
- `cibucan-media`: formats as MIME types with RFC 6381 codecs; open limits with well-known names, refused by name
  when nobody holds them; ranges on a time, unit or byte axis; picture and sound forms with typed views over a unit;
  the byte session kind `cibucan_media_session` and `ByteConverter`; abilities as the core's edges; the planner of
  every way a client can have an item, and `chain` through several engines; the contract suite and two mock engines.
- `cibucan-kit`: process, thread and reader sessions; `ByteStep`, a `ByteConverter` offered as the core's step;
  `Fallback` across devices from the same time; MPEG-TS and fragmented MP4 trackers; the two-second `Cutter`;
  Matroska and MP4 sliced from a time.
- `cibucan-pictures`: JPEG, PNG, WebP, GIF and BMP read, scaled and written as JPEG, PNG or WebP through the `image`
  crate, with a size limit, as one joined stage.
- `cibucan-text`: bytes to lines, lines split by key into outputs found while running, lines back to bytes.
- `cibucan-captions`: CEA-608 and CEA-708 captions read out of an MPEG transport stream, or out of its MPEG-2 and
  H.264 pictures, as what is on each service's screen each time it changes.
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
- `cibucan`: the contract for live flows. A change of an input's description travels in its place between units
  (`Run::described`, `Drain::described`, `flags::CHANGED`); a stage that cannot take one ends the chain with
  `Ended::Changed`. A flow says whether its units stand alone (`property::ALONE`); live, only such a flow loses its
  oldest unit to a full queue, counted per link (`Running::drops`). Requests to a run (`hold`, `ask`), from a run
  (`asking`, `ASKS`), handed back to the stage before or the feed, and from a host (`Running::{hold, ask}`);
  `request::GIVE_HELD`. A unit shown rather than read (`Unit::present`, the owner table's `present`) on a `Target`
  a run is opened with (`Step::open_to`). `testing::suite`, the rules any engine is accepted by, and
  `testing::within`, a test failing with words rather than hanging. An example of a run driven on the caller's own
  thread; the bench measures feed to drain through `Chain` and inline. What a lent slot holds, and that a run which
  does not write there puts its own unit in it (`Batch` does); what follows `GIVE_HELD`; a target may be the device a
  run makes its surfaces on. The suite holds no more units than a run lets out.
- `cibucan-media`: pictures described well enough to show: `bgra8`, 4:2:2, 4:4:4 and 10-bit layouts; matrix, range,
  primaries and transfer; the visible part; a pixel's shape and how to turn it; the device, readers and how many
  units may be held; what an alpha means, and `opaque` for a device's private format. `surface` names the surface
  kinds (`d3d11`, `cvpixelbuffer`, `ahardwarebuffer`, `mediacodec_output`) and fences once, and
  `target::D3D11_DEVICE`, an application's own device. `PictureDetail::damaged`, a picture its decoder made part of up.
  `SoundDescription` says where each channel is heard and its samples' formats, 24-bit ones included.
  `PacketDescription` says when packets stand alone, how H.264 and HEVC are framed, and their colour;
  `property::BIT_RATE`, `request::KEY_FRAME`; `TimeBase::{millis, place}`.
- `cibucan-ffmpeg`: the live contract: colour both ways, a filter to RGB by what is stated or the host's options, a
  bit rate held while an encoder runs, a key frame asked, a decoder that lost its place asking for one, `give_held`
  in decode and encode, packets' framing and colour; a D3D11 device multithread protected, its pictures naming the
  adapter's LUID, readers, how many may be held and the part shown.
- `cibucan-ffmpeg`: `steps::sample` makes interlaced, 10-bit and uneven-rate pictures, AC-3 5.1, several sound tracks
  and subtitles, and `sample::probe` reads a container back (counts and times per track); `tests/inputs.rs` runs
  such inputs whole, in this process and in the worker.
- `cibucan-mf`: a decoder engine on Windows' Media Foundation (`MfStep`): H.264, HEVC and AV1 through the graphics
  driver, to memory or to a `d3d11` surface, or on the processor, each an edge of its own; NV12 and P010, colour and
  shape as the stream states them, a change told at its picture, a key frame asked after damage. The example
  `mf-decode-speed` measures it.

- `cibucan-kit`: `slice::mp4`, and `slice::open` on an MP4: a plain or fragmented MP4 read as a fragmented one
  from the last sync picture at or before a time, its edit lists counted in, its tables walked as it is read.
  `SliceError::NotMp4` replaces `SliceError::Mp4`.
- `cibucan-kit`: `Fallback` gives up on a conversion that stopped answering for `QUIET` (30 s, `quiet_for`), and
  goes on on the next candidate; its caller is woken when that time passes.
- `cibucan-cli`: the program `cibucan`: `engines`, `ways FILE` and `convert IN OUT` (`--to`, `--from`, `--limit`,
  `--device`, `--engine`, `--force`) over the plugin libraries beside it, written beside the target and renamed when
  whole, with exit codes and words.
- `cibucan-ffmpeg`: `steps::sample::plain_mp4` writes a stream again as a plain MP4, its `moov` first or last.
- `cibucan-ffmpeg`: byte sessions on a device run on the libraries, in the worker, on each device they proved; the
  `ffmpeg` program is needed for none of them. `FfmpegConfig::quiet_ms` says how long one may be silent.
- `cibucan-kit`: `slice::places`, every time a Matroska or MP4 file can be begun at exactly, from its index alone;
  `segment::segments_at` lists the segments of an item whose pictures are handed on, and `Cutter::cutting_at` cuts
  there. `slice::open` begins a Matroska file at the picture a cue names, inside a cluster too.
- `cibucan-ffmpeg`: `steps::sample::cued_matroska` writes a stream again as a Matroska file with cues.
- `cibucan-media`: `edges::abilities_of` reads an engine's abilities back from its edges and `edges::open_of` opens a
  planned way, for a host that loaded the engine as a plugin; an open's options `to` and `device` say the codecs and
  the device, which an edge alone could not.
- `cibucan-media`: `codec` names DTS, TrueHD, PCM, Vorbis, VC-1, VP8, MPEG-1 and MPEG-4 Part 2, so a plan converts
  them rather than taking the track for absent.
- `cibucan`: `testing::Folder`, a test's own temporary folder, removed when the test ends.
- `cibucan-kit`: `places_beside`, where `beside` looks for a program.
- `cibucan-kit`: `output_within`, a program asked a question and held to a time for its answer, ended with what it
  started when it has not ended by then.
- `cibucan-ffmpeg`: `QUESTION` and `TRIAL`, how long the `ffmpeg` program may take to answer and to try a device.
- `cibucan-ffmpeg`: the step `still.image/jpeg`, one picture of a video as a JPEG: the first from a time on that is not
  blank. In this process or in the worker, which stops reading once it has it.

### Changed

- `cibucan-ffmpeg`: a conversion of an input not said to be whole gives its first output sooner. Its picture's
  decoder has 2 frame threads up to 1920x1088 and 8 above, not one per core; its rate is taken from 8 pictures, not
  20; and by the command a transport stream is no longer looked at for the whole of the look once its tracks are
  known. Sound decoders ask for no threads. A whole input's picture is decoded and encoded as before.
- `cibucan-ffmpeg`: what a machine has is proved only as far as it is asked. A conversion waits for the encoder of
  its one codec, and none when it copies; FFmpeg's own encoders are no longer proved for it, and `edges()` offers them
  as the build lists them, each proved by the first run that asks. A decoder the build has no way to put on a kind of
  device takes no proof. In mode `worker` every proof is the worker's. `devices()`, `abilities()` and
  `Library::found()` prove everything, as before.
- `cibucan-ffmpeg`: MPEG-2 with no bit rate asked is coded to a quantizer of 6 on the libraries too, as by the
  command, where it was given a rate for its size.
- `cibucan-kit`: `Slice::begins_at_ms` is the time of the slice's first picture, which a sound before it may precede:
  in a Matroska file whose cluster begins with sound, and in an MP4 whose first picture is after the time asked.
- `cibucan-ffmpeg`: a conversion decodes its picture on a thread of its own, so decoding and encoding no longer take
  turns. It holds a few more decoded pictures at most.
- `cibucan-media`: the session kind gained the `signal` slot, so its table's hash changed: an engine built before
  is refused at load.
- `cibucan`: the step and run kinds gained `open_to`, `described`, `hold`, `ask` and `asking`, and the owner table
  `present` (40 bytes): their hashes changed, and an engine built before is refused at load.
- `cibucan-ffmpeg`: the speed bench runs each way three times and keeps the median, makes 4K inputs of 40
  pictures, and keeps busy 1080p pictures off a device that cannot take them; its numbers are in the crate's
  `benches/README.md`.
- `cibucan-ffmpeg`: a byte session runs on the same parts as the steps. An encoded picture is made upright and scaled
  in the shape it is shown in; a size that changes opens the encoder anew in a transport stream; limits only lower;
  only pictures marked interlaced are deinterlaced; a track of which nothing decodes, and an encoder that gives
  nothing, fail the session.
- `cibucan-ffmpeg`: pictures marked interlaced are made progressive when H.264, HEVC or AV1 is encoded, also of an
  input said not to be interlaced: players of these want no fields. `deinterlace` = false keeps them, whatever is said
  of the input; it was ignored. MPEG-2 of an input said not to be interlaced keeps its fields as before.

### Fixed

- `cibucan-ffmpeg`: a chain of containers in the worker answered `bad value` for every failure. What the chain refuses keeps
  its status, and a worker that crashed or was killed answers `internal`.
- `cibucan`: a `Chain` with a stage that ends before its input does ends with it; a feed with more to give kept it
  waiting for ever.
- `cibucan-kit`: a process the system killed, as it does for memory, is said to have been killed; the error named what the
  process had last written, whatever that was about.
- `cibucan-ffmpeg`: the worker is looked for beside the plugin that wants it and in the folder above, before the running
  program's. In a host's plugin folder it was not found, and conversions ran in the host.
- `cibucan-ffmpeg`: pictures in full range (HEVC and Motion JPEG that say so) were described by FFmpeg's own names for
  them, `yuvj420p`, `yuvj422p` and `yuvj444p`, which `PictureLayout::of` refuses. They have the layout of any other and
  `range` = `full`, also where FFmpeg says it by the format alone.
- `cibucan-ffmpeg`: pictures in full range keep their light through a filter and an encoder. A stream that cannot say
  full range (MPEG-1, MPEG-2, and what Media Foundation and V4L2 encode) is made of pictures brought to limited range;
  a stream that began in one range goes on in it when its pictures change to the other.
- `cibucan-ffmpeg`: pictures another engine made in memory, in any layout of more than one plane but `yuv420p` and
  `nv12`, reached FFmpeg with their first plane alone, which could end the process.
- `cibucan-ffmpeg`: on the libraries, sound frames that share a transport stream's packet could come without a time
  and be lost from the output, where the look at the input ended before FFmpeg knew their length (a picture of a
  high rate filling it, for one). The split gives each the time after the frame before it.
- `cibucan-ffmpeg`: HEVC by `libkvazaar`, which takes only sides that are a multiple of 8, stopped with "Video
  dimensions are not a multiple of 8" for any other size, scaled or not. The sides are now what the encoder takes: a
  side made smaller is rounded down, and a picture not otherwise scaled is scaled to fit, its shape kept.
- `cibucan-ffmpeg`: for Android's encoders a picture made smaller could be given up to 8 more lines or columns than
  were asked for, the sides being the nearest multiples of 16; they are now those at or under. By the command, where
  its frames are filtered for MediaCodec, the sides are those multiples too.
- `cibucan-ffmpeg`: the first conversion of a process waited 2 to 4 s while everything was found, and the host kept
  150 to 270 MB from proving FFmpeg's own encoders, SVT-AV1 writing to its standard error meanwhile. In mode `worker`
  on x86-64 Linux with no graphics device: the first byte of a conversion asked for at the start in 0.2 to 0.5 s
  (0.15 to 0.2 s a minute later), under 3 MB more in the host, nothing on standard error; `edges()` takes under a
  third of the time it took.
- `cibucan-ffmpeg`: a worker program that was not there or did not start read as a machine with no device, or as
  libraries that could not be reached. It is said as that: in `why`, or among the failed as device `worker`, with
  where it was looked for, or what it said as it ended. A proof it could not run is not kept: it is said, and asked
  again.
- `cibucan-ffmpeg`: what one engine found answered for every other in the process, whatever worker each had, so one
  that converts in the host's process could hide a device that another's worker has. A proof is kept for the worker
  that made it.
- `cibucan-ffmpeg`: a device that could not encode one codec was offered for none: only a conversion that fails on a
  device takes it away now.
- `cibucan-ffmpeg`: the `ffmpeg` program had no time limit when asked a question or trying a device, so a program or a
  driver that hung held the host's thread for good.
- `cibucan-ffmpeg`: the libraries proved the first render node alone. A node that is named, by the host or by a
  conversion, is proved and opened by name, and one that is not there is refused saying so.
- `cibucan-ffmpeg`: with `keep_clock`, `starts_at_ms` is where the first picture is shown, not the first packet of any
  track, which is often a sound: two conversions of one broadcast begun at different pictures are now cut alike, and
  one already on the item's clock is not moved. On the libraries a host that tells 0 for a whole file whose first
  picture is later now has that picture at 0; tell it the picture's time (`Slice::begins_at_ms`). The command does so
  for a transport stream already on the told time, which it sees at the head of the input as it is written, and keeps
  that stream's times, so a jump of its clock is not closed. Any other input it counts from the earliest track, as
  before, so a sound before the picture makes the picture that much late.
- `cibucan-ffmpeg`: a key frame of the input whose picture a frame rate limit dropped was lost on the libraries: the
  next picture given takes its place. By the command FFmpeg carries it itself, up to two pictures late.
- `cibucan-ffmpeg`: pictures kept in fields (`deinterlace` of `Some(false)`) are coded and marked as fields by the
  command too, each field scaled by itself.
- `cibucan-ffmpeg`: a conversion that encodes sound, or a picture converted for its encoder, lost the memory of each
  frame: about 14 MB for a minute of sound.
- `cibucan-ffmpeg`: a change of the picture, in its size for one, could reach the encoder one picture late when it came
  just as the decoder's thread was asked for it.
- `cibucan-ffmpeg`: MPEG-2 did not open on the libraries for pictures of a broadcast, whose clock is not their rate;
  it counts in pictures of a rate its stream can say.
- `cibucan-ffmpeg`: a live input of which nothing decodes gave nothing for ever instead of failing the session.
- `cibucan-ffmpeg`: a system's decoder that took a live stream's packets and gave no picture was never left for
  FFmpeg's own.
- `cibucan-ffmpeg`: one of several sounds that stopped held a transport stream back for ten seconds.
- `cibucan-ffmpeg`: a track back after more than ten seconds was moved to where it had left off.
- `cibucan-ffmpeg`: a picture handed on into MP4 by the command was 60 ms off its sound when the sound was encoded.
- `cibucan-ffmpeg`: a change of picture size failed a conversion into MP4 or Matroska; the new pictures are fitted
  into the first size, with black where they do not fill it.
- `cibucan-ffmpeg`: a frame rate limit on the libraries lost the captions of the pictures it dropped.
- `cibucan-ffmpeg`: captions that came faster than the few pictures of a frame rate limit carry were ever later; the
  oldest are dropped after five seconds. The padding a broadcast sends between its captions took their room, so an
  ordinary one's were late at any limit; it is left out.
- `cibucan-ffmpeg`: under a frame rate limit on the libraries, a time without pictures was filled with the last one: a
  clock that is kept and jumped an hour forward cost an hour of them, encoded at once. None is given for it, and the
  captions waiting then come on the pictures after it.
- `cibucan-ffmpeg`: a time without pictures was followed by a key frame for each two seconds of it, one after another.
- `cibucan-ffmpeg`: where the sound comes to a jump of the input's clock a little after the picture, as a broadcast sends
  them, some of the pictures between were put out of their order and lost.
- `cibucan-ffmpeg`: in a chain of steps, pictures whose clock went back were dropped by a frame rate limit, and by the
  MPEG-2 encoder, until it was again where it had been; an encoder begins anew there.
- `cibucan-ffmpeg`: a transport stream joined in the last minute before its clock comes round to zero gave nothing until
  it had, on a kept clock, and began up to a minute early on the item's.
- `cibucan-ffmpeg`: a picture kept in two fields was scaled as one, the fields running into each other.
- `cibucan-ffmpeg`: the command deinterlaced every picture of an input said to be interlaced, the progressive ones too,
  and on a device none of an input nothing is said of; it deinterlaces those that are marked.
- `cibucan-ffmpeg`: the command made MPEG-2 at 200 kbit/s whatever the picture when no rate was asked for; it is made
  to a quality.
- `cibucan-ffmpeg`: x264 and x265 made groups whose first picture is not IDR, so a segment cut there needed the one
  before it.
- `cibucan-ffmpeg`: H.264 handed on into a transport stream had no parameter sets where a group begins with a picture
  that is not IDR, as many films' do: a segment cut there could not be decoded by itself.
- `cibucan-ffmpeg`: a stream handed on with its own clock kept lost its first pictures when they are decoded before
  zero and shown after it (B pictures).
- `cibucan-kit`: a transport stream's table packet whose adaptation field leaves no payload ended the tracker with a
  panic, and an MP4 box's long length cut in two made it give up on the stream.
- `cibucan-kit`, `cibucan-ffmpeg`: a line on standard error that is not UTF-8 ended the reading of what a process
  says; it is read to its end, 64 KiB of a line kept (`each_line`).
- `cibucan-kit`: an MP4 slice reads samples that lie side by side in one read.
- `cibucan-ffmpeg`: a session told where its output begins places the input's first frame there, not the first a
  decoder gave, and an encoder's priming packet no longer moves a transport stream's times by 21 ms.
- `cibucan-ffmpeg`: sound of more than four channels kept a container's clock in its description and counted samples
  in its times; both are the container's.
- `cibucan-ffmpeg`: the speed bench counted the processor time of its own watcher of memory against the steps run
  in its process, a third of a core on Windows; it looks seldom there, and its looks' cost is taken off.
- `cibucan`: a change of an output's description in mid-stream was told to nobody; it now passes through the chain.
- `cibucan`: a live chain dropped the oldest unit of any full queue, encoded data's included; it now drops only
  units that stand alone.
- `cibucan-ffmpeg`: sound of more than four channels (5.1 and 7.1 from AC-3, DTS, TrueHD, AAC) was refused; it is
  handed on interleaved, its `speakers` said, carried and mixed down by.
- `cibucan-ffmpeg`: a decoder described its first picture only; a new size, layout, colour, rate or sound layout
  in the stream is now a change told in its place, and a joined run carries a change between its parts.
- `cibucan-ffmpeg`: a decoder that left its device lost packets in its replay and kept describing the device's
  surfaces; it replays every packet it kept or says the gap (`GAP`, and asks a key frame).
- `cibucan-ffmpeg`: a filter or an encoder refused a new size or rate; a filter builds its graph anew, an encoder
  with its setup in the stream opens anew. A join wrote a file that lied about a second description; it refuses
  one that changes what it wrote.
- `cibucan-ffmpeg`: an interlaced picture encoded again was deinterlaced only when the input was said to be interlaced;
  of an input nothing is said of, the pictures that say they are two fields now are.
- `cibucan-ffmpeg`: a limit of at most raised a frame rate, a sample rate or channels below it; it only lowers.
- `cibucan-ffmpeg`: anamorphic pictures came out squeezed; `pixel_aspect` is said, carried, written and kept when
  scaling. A turned film's `rotation` is said, written, and made 0 by a filter held to it.
- `cibucan-ffmpeg`: a Video Toolbox picture held the wrong pointer and MediaCodec's were named `ahardwarebuffer`;
  the first is `cvpixelbuffer` as defined, other devices' are `ffmpeg.<device>`.
- `cibucan-ffmpeg`: FFmpeg locked a D3D11 device with a mutex of its own; it now holds `ID3D11Multithread`, the
  lock a receiver holds.
- `cibucan-ffmpeg`: a minute of sound before the first picture stopped a joined run, and a head read before any
  picture said a size of 0 and 90,000 pictures a second; a steady rate is said exactly, and a unit's moved place
  is what is decoded and written.
- `cibucan-ffmpeg`: a device's encoder through Media Foundation (`h264_mf`), held to a constant rate, skipped
  pictures (6 of 100) as packets of nothing, and the join failed on them; it is held to a peak (`pc_vbr`) in both
  modes, and a packet of nothing is not handed on. A join was given a subtitle track as sound; it is added as what
  its codec is, and a decoder refuses one in words. Interlaced pictures are encoded as fields.
- `cibucan-ffmpeg`: an encoder that took pictures and gave no packet ended its run `Finished`, with a file of no
  pictures; one that took units and gave no packet by its end, or gave fewer than half as many packets as it took
  pictures, now fails the run and says so.
- `cibucan-ffmpeg`: a device that stopped answering while it was proved, or in a chain on the libraries, held the
  host for good. What was found is kept once a process; each device and hardware encoder is proved in the worker,
  one a process, under a 10 s deadline, and left out in words when it does not answer; in mode `library` a whole
  chain on a device runs in the worker, and a worker that gives nothing for 30 s while it is given input is ended
  and its run fails.
- `cibucan-kit`: `Fallback` gave up on a source that paused: its quiet time ran from the first write while no input
  came. It now runs only while the conversion refuses input offered to it or its input has ended, and begins anew
  whenever it takes input or gives output; the FFmpeg worker's watch counts the same way.
- `cibucan-ffmpeg`: a run in the worker waited without end for the worker to exit once its output ended, so a
  driver that hung while the process ended held the run. The worker says when its chain finished and how many bytes
  it wrote; the host waits no longer than the quiet time, then ends it, and output given whole is no failure.
- `cibucan-ffmpeg`: finding proved each device in the worker and then opened every one in the host's process,
  which could block as a proof could. A device is opened there when a step of the process first uses it, once,
  under the proofs' deadline on a thread of its own; one that does not open fails that run in words.
- `cibucan-kit`: an MP4 sliced from a time gathered a fragment's samples by bytes and time alone: 64 million samples
  that last nothing and weigh nothing, in a `moov` within bounds, were held in one run. A fragment holds at most
  65,536 samples, a track that counts more samples than a table could size is refused, and sums of the file's
  numbers are checked where `usize` is 32 bits.
- `cibucan-kit`: an MP4 sliced from a time carried every track, and a chapter, subtitle or time code sample shown
  when the slice began kept its own time, minutes before, which moved everything for a reader that counts from the
  first frame. Pictures, sound and text are carried, others left out, and a text sample that began before is
  written at the slice's beginning with what is left of its duration.
- `cibucan-ffmpeg`: finding proved one candidate after another, 6.5 to 8 s cold here with the worker and 5 s on
  threads; candidates that share no device are proved side by side, four at most, their answers kept in order:
  4.3 to 4.9 s and 3.0 to 3.6 s.
- `cibucan-cli`: `convert` of an MP4 whose `moov` comes last failed without `--from`: the file was fed as a stream,
  which cannot be placed until its tables come. Such a file is read through `cibucan_kit::slice::open` at 0
  (`slice::moov_last`); one whose `moov` comes first is fed as it is.
- `cibucan-ffmpeg`: a decoder of the system's that opens where the machine has none (Quick Sync's, in a build that has
  it) refused every packet, and a session that passes over damage ended with nothing decoded. Until such a decoder
  gives its first picture its packets are kept, and FFmpeg's own decoder goes on with them.
- `cibucan-ffmpeg`: a broadcast joined where pictures sent after the first key frame are shown before it gave those
  pictures, which cannot be decoded, at times before the clock's beginning. They are not given.
- `cibucan-ffmpeg`: with FFmpeg 7 a picture of two fields, and a key frame, were not known as such once handed from one
  step to the next: interlaced pictures were coded as whole ones. Both are read by the flags every FFmpeg keeps.
- `cibucan-kit`: an MP4 with B pictures, sliced from a time, was written with pictures shown before they are decoded,
  which the format allows and FFmpeg reads late: the picture came two pictures or so after the sound. They are
  decoded earlier instead, and no offset is below zero.
