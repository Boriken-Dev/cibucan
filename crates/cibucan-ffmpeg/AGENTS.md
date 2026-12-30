# cibucan-ffmpeg — API header

A `cibucan_converter` engine on FFmpeg. Provider `FfmpegStep` (the kit's `ByteStep` over `FfmpegConverter`, and the
steps of `steps::Library`), id `cibucan_ffmpeg`, name `FFmpeg`, config `FfmpegConfig`; `plugin/` is its cdylib.
Feature `library` (default): conversions on FFmpeg's libraries through `ffmpeg-next` 8, the modules `library` and
`steps`, and the bin `cibucan-ffmpeg-worker`. The libraries' modes run in the host's process on every platform.
Without it, the `ffmpeg` command alone, when allowed. The `ffmpeg` program runs only when the host says so:
`mode = "command"`, or `command = true` beside the libraries' modes. Otherwise mode `none` answers no ability. The bin
`cibucan-ffmpeg-standin` is what the tests run in place of `ffmpeg`. `unsafe` is denied everywhere but
`src/raw.rs`, the modules under it and `src/installed.rs` (forbidden without the feature).

## Provider

```rust
pub struct FfmpegStep { .. };                     // Provider of Step; new(config), converter(), library(),
                                                  // TryFrom<FfmpegConfig>
pub struct FfmpegConverter;                       // impl ByteConverter; needs() names the program when allowed
impl FfmpegConverter {
    pub fn new(config: FfmpegConfig) -> Self;     // runs nothing; never fails
    pub fn mode(&self) -> &'static str;           // "worker" | "library" | "command" | "none"
    pub fn running(&self) -> u32;
    pub fn devices(&self) -> Vec<String>;         // ids of the devices that prove themselves; proves every one first
}
impl TryFrom<FfmpegConfig> for FfmpegConverter;   // checks hardware, devices, sound_tracks, mode
pub struct FfmpegConfig {
    ffmpeg: String = "ffmpeg", preset: String = "veryfast", audio_kbps: u32 = 160,
    sound_tracks: String = "first" /* | "all" */, max_sessions: Option<u32>,
    hardware: String = "automatic" /* | "off" | a device id */, devices: Vec<DeviceBound>,
    mode: Option<String> /* worker | library | command */, worker: Option<String>, command: bool = false,
    quiet_ms: Option<u32> /* the kit's QUIET when not said */,
}
pub struct DeviceBound { device: String, at_once: Option<u32> }
pub const SOFTWARE: &str = "software";
```

- `abilities()`: asks the build once (`-version`, `-hwaccels`, `-encoders`, `-decoders`, or the libraries when there
  is no program), then proves every device for every picture codec, which takes its time; `devices()` and `edges()`
  do too. On the libraries the devices are the default one of each `Api`, those the config's `devices` bound and the
  chosen one; the command, when allowed, proves what the libraries do not have, with a second of a test picture per
  codec. Failures go to `Abilities::failed` and are kept (not what could only not be asked, below). No FFmpeg: no
  ability, `why` says so; `open` is `not found`.
- Abilities: `video/*` to `video/mp2t`, `video/mp4`, `video/x-matroska`, lossless and converting (every well-known
  limit), and sound alone to `audio/mpeg` and `audio/aac`. `seek` is `by_input`: a `Spec::range` is refused; give
  the input from the time and say where with `StreamSpec::starts_at_ms`.
- `Spec::from` of `video/*` or `audio/*`: FFmpeg finds the container out for itself, by its own bounded probe (1 MiB
  to know it, then the same look at the tracks as for a named one). `Spec::to` is never a pattern.
- `open`: a converted picture runs on the asked device, else on each proven device for its codec in turn, then the
  processor, through `cibucan_kit::Fallback`; a device at its `at_once` is passed over; a device that fails
  is not offered again, nor one that was quiet for `quiet_ms`. A device the libraries proved converts on them, in
  the worker in both modes where there is one. `Spec::device = "software"` keeps it off devices and off the system codecs.
- Device ids: `cuda:N`, `vaapi:<render node>`, `qsv:<render node or adapter>`, `videotoolbox`, `mf`, `mediacodec`.
- A device that is named, by the config's `hardware` or by `Spec::device` (there any render node), is the one the
  libraries, the worker and the command open; a render node that is not there is refused saying so, and nothing is
  asked of it. Another device that only `Spec::device` names (`cuda:1`, a Quick Sync adapter's number) is proved on
  the libraries only when the config's `devices` lists it. From memory the libraries encode with NVENC and Quick
  Sync, not VAAPI: on a VAAPI node they decode (in a chain of steps) and the command encodes.

## What is proved, and when

- `new()` proves nothing. `open()` waits only for what its conversion may run on: the encoder of the one codec it
  encodes, on the asked device or else on each. A copy, or `device = "software"`, proves nothing, and FFmpeg's own
  encoders are not proved for a byte session. Before a device decodes, one proof more: that it decodes the input's
  codec. With the command allowed, a device whose codec the libraries refuse and the command takes is tried on the
  libraries for the other codecs, since one they have for any is not the command's.
- A chain of steps proves each encoder it names before it starts.
- Each proof is made once in the process by whoever is asked for it, a worker or this process's threads, and kept:
  two who ask at once wait for one, and engines with the same worker share it. One worker's answer is never taken for
  another's, so engines with different workers each prove for themselves.
- What could not be asked (the worker does not run or did not start, no thread) is not kept, and is asked again. It is
  said meanwhile: `Abilities::failed` names the device, the codec and why; `Library::found()` is that error, and
  `edges()` has none, with it as `why`.
- A device that refuses a codec while a conversion of this engine runs on it may be full (NVENC's sessions): the
  refusal stands while the device is in use and is asked again once, when it is free.
- In mode `worker` every proof is a process of the worker's: nothing of it is loaded or held in the host's process,
  and nothing it writes reaches the host's standard error or output. One that dies or does not answer within
  `steps::DEADLINE` is that candidate's no, with why.
- In mode `library` the host chose its own process: FFmpeg's own encoders are proved there, one at a time and only
  those asked for (a chain's, or all by `Library::found()`). The memory a proof takes stays with the process, 150 to
  270 MB for all of them as measured on x86-64 Linux, most of it SVT-AV1's, which also writes to standard error.
  Devices and hardware encoders are proved in the worker where there is one, else on threads.
- What the machine has is answered at any time, at start too, with no conversion running: `abilities()`, `devices()`,
  `Library::found()`, `edges()`. A host that would have the waiting over before the first conversion asks then; a
  conversion asked for meanwhile waits for its own proofs alone, one under way shared.

## A worker that cannot be used

A worker that was wanted and is not there, or does not start, is said as that, with why, and never answers as a
machine that has nothing. It is wanted when `worker` names one, in mode `worker`, and with no mode said.

- Not there: `TryFrom<FfmpegConfig>` refuses a named one, or mode `worker`, with the path, or with every path looked
  at: the folder of the library (or program) this crate is in and the one above, then the
  running program's two. `new()` never fails: `Abilities::why` says the same.
- Does not start (it cannot be spawned, or ends without answering even when asked nothing of a device): in mode
  `worker` with no command, `Abilities` has no ability and `why` names the program, its exit status and its last line
  of standard error; `edges()` has none and the same `why`; `Library::found()` is that error; `devices()` is empty.
  Nothing of it is kept: it is asked again.
- Where something else converts (mode `library`, the command, or no mode said and no worker found, which converts in
  the host's process), the abilities are offered and `Abilities::failed` has one entry of device `worker` saying it.

## Steps on the libraries (feature `library`)

In the modes `library` and `worker`, `edges()` gives the byte sessions' edges (`ability{at}`) and these, each with
`joins = "ffmpeg"`, so the planner hands neighbours over as one stage and they run as one `steps::Pipeline`:

| edge | takes | gives |
| --- | --- | --- |
| `split` | `bytes` of a container in `steps::CONTAINERS` | `media.packets`, picture track and sound track, shared |
| `decode`, `decode.sound` | packets | `picture.frame` / `sound.samples` in memory |
| `decode.<device>` | picture packets of a codec the device decoded here | pictures on its surface (`surface_of`) |
| `download.<surface>` | pictures on that surface | pictures in memory (the one copy) |
| `filter.picture` | pictures | scaled (`width`, `height`), `layout`, `frame_rate`, `interlaced` = false, `rotation` = 0 |
| `filter.sound` | sound | `sample_rate`, `channels` (down-mixed), `format` |
| `encode.<encoder>` | pictures (on the surfaces it proved it takes) or sound | packets; `bit_rate` held, and for pictures held anew while it runs |
| `join.<type>`, `join2.<type>` | one track, or a picture and a sound track | `bytes` of that container |
| `cues` | packets of one subtitle track (`medium` = `text`) | `text.cues`: screens, as `cibucan_media::cues` says |
| `still.image/jpeg` | pictures in memory, `yuv420p` | `bytes`: one JPEG, square pixels, then the end |

- `split` with the option `text_track` (a number, from 0 among the subtitle tracks) gives that track alone, for
  `split`, `cues`: the reader passes over every other track, and a Matroska file or an MP4 is not read into before
  its packets (its head says what the track is). No `text track N`: the run fails; a value that is no such
  number, or a run without `split`, is refused. Without the option `split` gives
  every track, the picture first, which `cues` refuses. The description of a subtitle track also says its `title`,
  `forced`, `hearing_impaired` and `default`, where the container marks them.
- `still.image/jpeg` (where the build writes MJPEG) gives the first picture from the option `after_ms` on (milliseconds
  from the first picture the input shows; 0) that is not blank, looked for until `look_ms` (10,000) after it; with none
  in that time, the first from `after_ms` on; for an input that ends before it, its last. Blank: one flat colour, but
  for noise and a speck. A faint picture gives way to clearer ones as long as each comes within 0.4 s, so a fade in is
  given where it can be seen. Its size is what `filter.picture` before it is held to. It ends once it has its picture, and
  takes no more input.
- `cues` reads `subrip`, `ass`, `ssa`, `mov_text`, `webvtt`, `hdmv_pgs_subtitle`, `dvd_subtitle` and `dvb_subtitle`,
  each where the build decodes it (`ssa` not in FFmpeg 8, which calls such a track `ass`; pictures also where it
  writes PNG): the edge's `codec` limit lists them. Teletext is not read. Output: a `CueDescription`; each unit a
  `CueScreen`.
  - A screen is given when its packet is read, never held for its end. Text's clears and overlaps are given once
    the next packet shows nothing comes before them, or at the end of input; a screen's `length` says them sooner.
  - No side of a canvas or picture is over 8192, and a screen's pictures (a broadcast's regions too) hold no more
    in all than 8192 by 8192.
  - A packet that cannot be read, or claims more than its canvas holds, is passed over: the next screen is flagged
    `GAP`, `state()` counts them, and the run goes on. A track begun in the middle gives nothing until it says a
    whole screen.
  - A time that goes back, or a unit flagged `GAP`, opens the decoder anew.
  - Every style but italics, and ASS drawings, are taken off; positions of text are not said.
  - A broadcast's page says `time_out`, not an end. FFmpeg's DVB decoder takes a canvas size from the first display
    definition only (720x576 with none), and gives the regions of a page seen before its page was whole in part.
  - A split that begins a track at a time is not there: begin the input there (`cibucan_kit::slice`).

- `Library::found()` asks the libraries this process loaded, and proves everything: each encoder encodes 12 test
  pictures or a second of sound; each device kind in `DEVICES` opens, decodes a stream an encoder just made (only of
  the codecs the build's decoder has a way to on that kind) and each hardware encoder is tried on its surfaces. Only
  what worked is in `Found`; the rest is in `Found::failed`.
- `Library::edges()` proves the devices and hardware encoders only: FFmpeg's own encoders are offered as the build
  lists them, each proved by the first run that asks, and one that fails is no edge afterwards.
  `Library::for_edges(edges)` trusts edges a host already chose (the worker's way).
- Each candidate is proved apart, one a process, in the worker (`prove encodes|opens|decodes|takes ...`, the device
  named last when one is, beside `steps`), side by side when they share no device (four at most; their answers kept
  in their order), under `DEADLINE` (10 s); one that does not answer is ended, left out, and `Found::failed` says it
  did not answer. With no worker it is proved on a thread under the same deadline, and a thread that does not answer
  is left behind, holding what it held. `Library::with_worker(path)` names the worker;
  `Library::proving(worker, deadline)` finds for itself alone. Finding opens no device in the host's process: a
  device is opened there when a step of this process first uses it, once, under the same deadline on a thread of its
  own (`DeviceFound::opened` says whether it was); one that does not open then fails the run that uses it in words,
  and every later one with the same words.
- Every packet and picture unit holds one of the libraries' references; `share` adds one. A device's picture keeps
  its frame pool alive; a decoder holds at least two pictures in flight.
- The live contract, by part:
  - A changed input description: `decode` takes only the same codec, setup and time base; `filter` gives what its
    graph holds and builds one for the new size, layout, rate, pixel shape or turn, its output said again only when
    it differs; `encode` of a stream with its setup inside gives what it holds and opens anew at the next unit (a
    key frame, a new description), and with a setup said once (`global_header`) answers unsupported; `join` takes a
    second description only when codec, setup, size, sample rate, channels, pixel shape, turn and clock hold (in a
    transport stream, pictures carry setup and size themselves: codec and clock). Unsupported: the host plans
    anew. A part's own change is told before the first unit of the new one, and a joined run carries a change
    between its parts in the same place (`Pipeline`'s routes read `changes`, as the runner does).
  - `decode` compares each frame with what it said: a new size, layout, colour, pixel shape, rate or sound layout
    in the stream is a change. Planar sound of more than four channels is handed on interleaved in one part
    (`planar` false); `speakers` is said from the frame's layout, and filters and encoders build theirs from it.
  - `decode.<device>` whose device fails goes on in memory: it replays every packet it kept since the last place to
    begin at (600 at most), emptying the decoder when it is full, drops what it already gave, and says the change
    (no surface, device or readers) in its place. When it could not keep them all, it drops what comes until a
    unit that `BEGINS`, marks the first unit after `GAP`, and asks `media.key_frame`.
  - `encode` of pictures answers `hold(bit_rate, at_most | exactly)` by ending the encoder and opening it anew at the
    next picture, which begins anew (key frame) and changes the description; refused for sound and for a setup said
    once up front (`global_header`, what MP4 and Matroska want). It answers `ask(media.key_frame)` by coding the
    next picture by itself. Anything else: unsupported.
  - `decode` that meets a `GAP` without a place to begin at asks `media.key_frame` of what feeds it, and gives
    nothing until a unit that `BEGINS`.
  - Decoded pictures and sound are said to stand alone; packets only for a codec whose pictures are all coded by
    themselves.
  - `give_held` (the core's request): `decode` sends its end, gives every frame and is flushed to take packets
    again; `encode` of pictures ends its encoder, gives every packet, and opens anew at the next picture (a key
    frame, the description told again in its place). A pipeline asks each part in turn, once what the parts before
    it gave has reached it. Sound encoders and filters refuse it (unsupported).
  - Packets of H.264 and HEVC say their framing: what the setup decides when split from a container (`avcC` and
    lengths of 4 in MP4 and Matroska), start codes from the libraries' encoders; nothing when nothing decides it.
    Their colour is what the stream's parameters or the encoded pictures state.
  - Colour: a decoder states the matrix, range, primaries and transfer its frames say, and nothing it does not; an
    encoder writes what the description states. A picture in full range has the layout of any other (`yuv420p`, not
    FFmpeg's `yuvj420p`) and `range` = `full`. Filters keep the range they are given. An encoder whose stream cannot
    say full range (MPEG-1 and MPEG-2, Media Foundation's and V4L2's in FFmpeg) is given such pictures brought to
    limited, and its packets say `limited`; one whose pictures change their range goes on in the range it began with.
    `filter.picture` converting to RGB uses what is stated, else the
    options `matrix`, `range`, `primaries`, `transfer` of the host's. Option `b_frames` caps B pictures in a row.
  - Limits: `exactly` is made whatever the source; `at_most` acts only when the source is above it (a rate the
    source does not say is left as it is). `filter.picture` obeys `rotation` held to 0 (`exactly` or `at_most`): it
    turns the picture (`transpose`, or both flips) before it scales, so sizes are of the upright picture; it makes
    no other turn. A picture whose pixels are not square, scaled under a limit, is fitted in its shown shape in
    square pixels (720x576 at 64:45 to a width of 640 is 640x360); else its `pixel_aspect` is carried.
    Where a `frame_rate` limit drops pictures, their captions (ATSC A/53) go on the next one given. Held `at_most`, a
    second or more without a picture is given none; held `exactly`, up to ten seconds are filled with the last one.
    A clock that goes back by more than a second: `filter.picture` goes on from there, and `encode` of pictures ends
    its encoder and opens one anew. `split` hands on the input's times as they are, and a `join` writes forward only:
    what comes after a clock went back is written a tick apart, unless the host moves its units.
    A picture kept in fields is scaled field by field.
  - `decode` that passes damage over and has given nothing after 600 packets fails the run (a live input has no end
    to say it at).
  - A system's decoder that has given nothing after 150 packets is left for FFmpeg's own, which is given the same
    packets.
  - `mpeg2video` reads its rate from its time base and takes only those MPEG-2 writes, so `encode` counts in pictures
    of the next such rate at or above theirs and gives its packets on the pictures' clock.
  - Split says a track's `pixel_aspect` (the container's, else the stream's), `rotation` (its display matrix, to
    the nearest quarter turn clockwise), and `frame_rate`: the stream's exact rate when the average agrees within
    5%, else the average; none above 1000 a second, and no size of 0 (a head read before any picture came says
    neither). Decode says the frame's shape (the container's word first) and the track's turn; encode and join
    write both.
  - Surfaces (`surface_of`): `d3d11va` makes `d3d11` (part 0 the array texture, `offset` the slice),
    `videotoolbox` makes `cvpixelbuffer` (part 0 the `CVPixelBufferRef`, `data[3]`), as `cibucan-media::surface`
    defines them; every other device makes `ffmpeg.<device>` (`FFMPEG_SURFACE`): FFmpeg's own frames, read by
    these steps alone through the unit's frame, part 0 the device's object (`data[0]`, else `data[3]`).
  - A unit's `start` and `order` are what is written and decoded, also when a holder moved them.
  - `join` holds up to 64 MiB of one track's packets before every track is described, so a track far ahead of
    the other (a minute of sound before the first picture) does not stop the split.
  - `decode.d3d11va`: FFmpeg's `lock` and `unlock` of the device are `ID3D11Multithread::Enter` and `Leave`, the
    lock `surface::D3D11` tells a receiver to hold; the mutex FFmpeg made for itself is closed when the device
    opens. The device is made multithread protected; the decoder's pool is made bindable by shaders
    when the driver allows (`readers` then names `shader` beside `video_processor`), with 16 spare surfaces
    (`held`); the description names the adapter's LUID (`device`) and the shown part of a padded texture
    (`visible`).
- A run wakes its runner when a part could move (a unit back to a pool, bytes from the worker): it never sleeps.
- `split` must open before anything is described, so it is its own stage; a host opens a whole chain (from
  `split` to `join*`) as one `Open` when it wants the descriptions of the tracks through to the end.
- Worker: a whole chain (`split` to `join*` or `still.*`, `steps::whole`) and a track read to cues (`split` to `cues`,
  `steps::cued`) in mode `worker` run as `steps::WorkerFlow` in one worker process. The container's bytes go to it;
  a whole chain's container bytes come back, a track's description and screens in frames. Its words:
  `steps <edges> -- <property:compare:value>... -- <name=value>...` (`words_of`, `work_steps`). In mode `library` a
  whole chain with a device's decoder or encoder (`on_a_device`) runs there as well; `split`, `cues` runs in the
  host's process, as does `cues` over packets, a chain cut in parts, or any with no worker: there a decoder that
  crashes ends the host, and a device that stops answering stops the run's thread with it, and what it holds. Mode
  `command` has no way to cues: `open` answers unsupported.
- A track read in the worker is the run it is in this process: the same description, units (place, length, order,
  flags, part 0 byte for byte), end, and refusals with their status and words. `text_track` is checked at `open`,
  in both. A worker that fails (it crashed, was ended, or answered with what is no frame) fails the run with the
  status `internal`, as a conversion's does; a refusal keeps the status a run in this process gives it
  (`bad value`, `unsupported`, `not found`), so only the former is worth another worker. A screen made before a
  failure is given before it.
- The frames, on the worker's standard output, each flushed as it is made: a byte for the kind (1 description,
  2 unit, 3 failure), the body's length as 4 bytes little-endian, and the body in guatiao's wire encoding: a
  `CueDescription`; `at`, `length`, `order`, `flags` and `part`; or `status` and `why`. A description is at most
  16 MiB, a unit 80 MiB (a screen's pictures hold 8192 by 8192 pixels in all, a byte each before PNG), a failure
  64 KiB: a longer one is refused before anything of it is held. The host holds 64 MiB of screens not yet taken,
  and one frame more.
- What a chain in the worker refuses keeps its status: a chain of containers says it last on standard error
  (`steps::FAILED`, the status as a number, `: ` and why). A worker that crashed or was killed answers `internal`.
- A worker that stopped answering is ended, and the run fails in words: while its output is read, it neither took
  the input offered to it nor gave output for `QUIET` (30 s; `WorkerFlow::quiet_for`), or gave nothing for that time
  after its input ended. The time begins anew whenever it takes input or gives output, as the kit's `Fallback`
  counts it: a source that pauses is not a worker that stopped. A worker whose chain finished says so last on
  standard error with the bytes it wrote (`steps::FINISHED`); once its output ended, or all of those bytes were
  read, it is waited for no longer than its quiet time, then ended: output it gave whole is no failure.
- Encoders by name are chosen from what the build has: H.264 `libx264` then `libopenh264`, HEVC `libx265` then
  `libkvazaar`, AV1 `libsvtav1`, `librav1e`, `libaom-av1`. An LGPL build is the normal case; no GPL-only filter is
  used. The system's encoders (`*_mf`) get NV12, and their stream setup is read from the first packet when they give
  none at open. They are held to a peak rate (`rate_control` `pc_vbr`): under `cbr` a device's encoder skips
  pictures.
- A picture's sides are what its encoder takes, by the libraries and by the command. `libkvazaar` opens for none but
  multiples of 8, and Android's (`*_mediacodec`) codes in 16s; the others take even sides, or pad them themselves,
  and nothing is done for them that was not. A side made smaller is rounded down and is never over what was asked.
  `libkvazaar`'s is scaled to fit where nothing else scales it (854 by 480 becomes 848 by 480), and how wide a pixel
  is keeps the shape shown, in numbers of 16 bits; an input that says no shape is taken as square. Android's loses
  what is over at its edges instead (1080 lines become 1072). Where the system's encoders are tried first, the filter
  does not know which will open: `libkvazaar`, coming last, scales what it is given itself.
- AAC from a transport stream (ADTS) is given as raw AAC with its setup made from the stream, so MP4 and Matroska
  take it; nothing is copied, the header is skipped.
- `Pipeline::reporting(sink)` records per call nanoseconds of each part (`Timing`); `steps::sample::make` makes a
  test input with what the build has: a size, rate, busyness, pictures interlaced, of 10 bits or at uneven times,
  B pictures, sound (its encoder, channels, tracks), subtitles, and seconds of sound before the first picture
  (`sound_lead`), pixels not square, a turn, and a second size (`then`). `steps::sample::probe` reads a container
  back: each track's medium, codec, count, times, sizes, shape and turn;
  `steps::sample::plain_mp4` writes one again as a plain MP4, its `moov` first or last,
  and `cued_matroska` as a Matroska file with cues (what `make` gives is a stream and has none).
  `sample::cue_track(codec, canvas, &[Cue])` makes a subtitle track with the libraries' encoders (every codec `cues`
  reads but PGS, which FFmpeg does not write), and `make_with` puts such tracks in a sample.
- An encoder that took units and gave no packet by its end, or fewer than half as many packets as it took
  pictures, fails the run in words (at its end, or when `give_held` or a new description ends it): never `Finished`.
- An encoder's packet that holds nothing (Media Foundation gives one now and then) is not handed on. A join adds a
  track of subtitles as what its codec is; `decode` refuses one in words (`cues` reads it). Interlaced pictures are encoded as
  fields (`INTERLACED_DCT`, `INTERLACED_ME`).
- Two designs looked equal for where a chain's description comes from at run time: a slot to describe a run's input
  late, or opening whole chains. The second needs nothing new in the core's kinds and is simpler to bind from a
  second language, so it is the one here.

## Byte sessions on the steps

`library::Conversion` is what a session asks, and the worker's words for it. `steps::conversion::run` makes it: a
`Split` over the input with a reader thread of its own, the parts between by hand-made routes, a `Join`, and the
output written on the caller's thread, which waits on a `Bell` the parts ring. What a part does holds for a session:

- An input that comes as it is made (the word `ahead` not said, so `StreamSpec::whole` was not `Some(true)`): the
  picture's decoder has `arguments::live_threads` frame threads (2 up to 1920x1088, 8 above or with no size said,
  never more than the cores), a split waits for 8 pictures to know their rate (`fpsprobesize`), and the command also
  gets `-threads:v`, `-threads:a 1` for sound it encodes, `-fpsprobesize` and, for a transport stream,
  `-scan_all_pmts 0`, without which the program waits out its whole look. A sound decoder of the steps has one
  thread always. A picture handed on has no such word: its split waits for 8 pictures either way. Never
  `-flags low_delay`: it breaks the order of B pictures. The system's decoders are opened as before, and the steps of
  a chain (`decode`, `split`) are not told whether their input is live.
- An encoded picture is held to `rotation` 0, 4:2:0 of 8 bits (`nv12` for a device's encoder) and the limits, by
  `filter.picture`; one handed on keeps its turn and shape.
- Pictures marked interlaced are made progressive, by the command as well, and no other is touched, whatever is said of
  the input. They keep their fields when `deinterlace` is `Some(false)`, and in MPEG-2, whose players show fields, when
  the input is said not to be interlaced.
- Fields kept are coded and marked as such in H.264 (libx264) and MPEG-2, each field scaled by itself, in their order.
  The libraries do so picture by picture. The command does so where `deinterlace` is `Some(false)`, and marks every
  picture or none: all of them, unless the input is said not to be interlaced, when it writes whole pictures. HEVC and
  AV1 come out as whole pictures both ways, as does anything libopenh264 encodes. A graphics device's scaler and
  encoder do with fields what they do: by the command they are not told of them.
- Only a transport stream has its setup in the stream, so only there an encoder opens anew at a new size. MP4 and
  Matroska keep the size and pixel shape of the first pictures: later ones are fitted into it, whole, with black
  beside or above.
- `StreamSpec::keep_size` of `Some(true)` keeps the first size in a transport stream too. A picture it could have
  handed on is encoded, since that is the only way to hold its size. It is `Conversion::keep_size` on the libraries and
  `size=first` in the worker's words; the command keeps the first size whenever it encodes.
- With `keep_clock` and `starts_at_ms` an encoded picture's keyframes are the first picture of every two seconds of that
  clock where the input is in another codec, or where `StreamSpec::clock_keyframes` asks for it. Else a picture encoded
  in the codec it is in keeps the input's. `SessionInfo::clock_keyframes` is `Some(true)` where they are the clock's for
  certain: not for an input whose codec nobody said, unless it was asked, and never for a picture handed on.
- A transport stream of several sounds waits 2 s for one that is quiet, not the muxer's 10.
- A track that was away is placed where the others are when it comes back.
- A jump of the input's clock (back by over 1 s, ahead by over 10 s) is closed where the output counts for itself or
  was told where it begins (by the command, not from a transport stream already on the time it is told: below), each track on its own side of
  it for up to 5 s; less than that ahead is time without pictures. A transport stream's clock that comes round to zero goes on, past its 33 bits.
- On a kept clock (`keep_clock` alone) a jump ahead is in the output as it is. One back by over 1 s ends the
  conversion on the libraries with the status `error::CLOCK_WENT_BACK` (`error::is_clock_went_back`): a byte session,
  its step (`ability<N>`), on a device, and in the worker, which leaves with exit status 86 to say it. Before the
  error, everything read from before the jump is given out: decoders, filters and encoders are emptied and the
  container is finished. Nothing from after it is, and no more input is taken. No time comes with the error. The
  pictures shown before the key frame at the jump but sent after it are on the new clock, so they are after it. By
  the command nothing says it (below). The steps of a chain (`split`…`join`) keep the input's times as they are and
  never stop for this.
- How long that ending may take: the input is read on only for what other tracks still have from before the jump,
  until each came to it, or one is 5 s past it, or the input has been waited for 5 s in all, or has given nothing for
  2 s. Then the parts finish. One that fails there does not change the error; when nothing has moved for 10 s (time
  spent writing the output is not counted) they are left behind, what they held with them, and the error is answered.
  In the worker that ends with the process; in the host's process such a thread stays. A slow reader is waited for,
  and a session cancelled or whose reader went away answers as at any time.
- A container's reader holds a track's last packet until the next begins. So from an input that goes silent after
  the jump, a track that sent nothing from the other side of it may lose its last packet.
- Captions of pictures a `frame_rate` limit drops go on the next ones given, 31 pairs to a picture, without
  their padding. Those that waited 5 s are dropped, a picture's pairs together.
- Where key frames are the input's, one of a picture a `frame_rate` limit drops goes to the next picture given. By
  the command FFmpeg carries it itself, one or two of the output's pictures late (7.1), and cannot be told otherwise.
  An encoder asked for a key frame (`media.key_frame`) still makes its next picture one, whatever the input's are.
- `Encoding::device` (`OnDevice`; the words `device=`, `decoder=`, `which=`) names the one encoder tried and where the
  picture is decoded; the filters work in memory. Black pictures made for sound are the processor's.
- A track is left out when it shows nothing for `PATIENCE`; one of which nothing decodes fails the session.
- The join is `prompt`: it holds little, so an output nobody reads stops the input soon.

## Functions

- `media::ProcessSpec::of(&Spec) -> Result<ProcessSpec, String>`; `media::container_of(&Format)`.
- `arguments(&ProcessSpec, &Settings) -> Result<Vec<String>, Refusal>`: the `ffmpeg` words, reading `pipe:0` and
  writing `pipe:1`. `encoders(..)`, `encoded_video_codec(..)`, `output_info(..)`, `Keyframes`, `Settings`, `Refusal`.
- `Hardware::of(id)`, `id()`, `name()`, `input_arguments()`, `filters(deinterlace, width, height)`,
  `encoder_arguments()`, `proof(encoder)`; `Api::{name, named, hwaccel, encoder, keeps_frames}`, `APIS`.
- `Ffmpeg::new(program)`, `program()`, `version()`, `hwaccels()`, `encoder_names()`, `capabilities()`,
  `proves(&Hardware, encoder) -> Result<(), String>`; `parse_codecs`, `parse_hwaccels`, `render_devices`, `license_of`.
  Each question to the program ends within `QUESTION` (10 s) and each trial of a device within `TRIAL` (20 s): past
  that the program is ended with what it started (`cibucan_kit::output_within`), and the error says which command did
  not end.
- `library::Conversion::{of, can_be_made, encoders, words, from_words, run}`, `library::Tracks`, `library::work`,
  `library::capabilities`, `library::say`, `WORKER`, `PACKED_WORKER` (feature `library`).

## Gotchas

- With `keep_clock` and `starts_at_ms` the input's first picture a decoder can begin at is shown at that time, every
  track moved with it; where the input's own time for it is that already, within the millisecond, nothing is moved.
  Sound alone made of an input with a picture goes by that picture too; an input with none, by its first sound. The
  libraries hold the sound that comes before the picture until it is there: at most 5 s of it where no picture at all
  comes, and 4096 packets.
  - The command promises that only for a transport stream (`from` `video/mp2t`, `video/*` or `audio/*`) read to be on
    the told time already: a file, or a recording begun in the middle. Its times are kept (`-copyts`, `-itsoffset`),
    and so, as with `keep_clock` alone, a jump of its clock is not closed: ahead, it is in the output; back, see below.
    The libraries close it.
  - Any other input, one whose head does not say its time, and MP4 and Matroska: `ffmpeg` counts the input from its
    earliest track (`-output_ts_offset`), jumps are closed, and the picture is late by as long as it begins after the
    input's first packet of any track: the sound that leads it, and the pictures before the first a decoder can begin
    at.
  - The head is read as it is written, and `ffmpeg` is started at the first time the stream says that is over 30 s
    from the told one, so a live input is held for its first packets only. Nearer, it is started at the first picture
    (sound alone: the first time) within 4 MiB and 500 ms of the first input, the time looked at as more comes; past
    either the input is taken not to be on the told time. MPEG-2, H.264 and HEVC pictures are read.
- With `keep_clock` alone the input's times are kept (`-copyts`), in a transport stream or fragmented MP4 only
  (`Refusal::Clock` otherwise). A picture decoded before zero and shown at or after it is written as decoded at zero;
  what is shown before zero is left out.
- `max_rate_kbps` is the whole output's: the picture gets it less `audio_kbps` (at least 200), with a buffer twice
  that. Changing it means a new session.
- MPEG-2 with no rate and no `quality` is coded to a quantizer of 6 (`-q:v 6`), on the libraries as by the command.
- Sound mixed to stereo or held to fewer channels is done on the libraries as well; a lower sample rate and a
  constant `quality` are the command's, and refused when the command is not allowed.
- Tests on a real FFmpeg: `CIBUCAN_TEST_FFMPEG=/usr/bin/ffmpeg cargo test -p cibucan-ffmpeg --test
  real_ffmpeg -- --ignored` (needs `ffprobe` beside it; `CIBUCAN_TEST_MODES=library,command` limits the modes). They
  make their inputs with what the build has, so an LGPL build passes.
- The tests that use `tests/support/broadcast.rs` (feature `library`) make broadcasts and read them back with the
  libraries alone, and convert them in the modes `library` and `worker`; `CIBUCAN_TEST_FFMPEG` adds `command`,
  `CIBUCAN_TEST_MODES` keeps some. Without `libx264` they say what they did not try.
- The command drops the captions of pictures a `frame_rate` limit drops.
- The command takes a stream that returns after 10 s for a jump of the input's clock.
- The command fills a time without pictures with the last one under a `frame_rate` limit (`-fpsmax` makes a constant
  rate, and FFmpeg refuses it with any other `-fps_mode`): on a kept clock that jumps ahead, all of the jump.
- The command on a kept clock that goes back gives no picture and no error until the clock is again where it was; one
  that goes back to over a minute before the stream began is taken for one that came round to zero, and goes on, by the
  libraries as well.
- The command on a kept clock gives nothing of the last minute before a transport stream's clock is at zero, when
  joined in it. `-correct_ts_overflow 0` gives it, and is not asked for: with it no clock that goes back goes on.
- Not handled, FFmpeg's: a PID whose codec changes keeps the codec first listed (nothing more of it comes out); an
  MP4 with negative composition offsets is read with its pictures late by the depth of their reordering. An ignored
  test shows each of these, and four of the command's: the captions, the stream that returns, and a kept clock that
  jumps ahead or back.
- `CIBUCAN_FFMPEG_WATCH=<seconds>` prints every so often what each thread of the steps is doing (`steps::doing`),
  for a run that stops.
- A look at a transport stream that ends early leaves the frames after the first of a sound's packet with no time
  and no length (FFmpeg's; `ffprobe -scan_all_pmts 0 -fpsprobesize 8` shows `N/A`). The `ffmpeg` program times them
  itself; `split` does the same, so anything else that reads packets after a short look has to.
- Speed: `CIBUCAN_BENCH_FFMPEG=<ffmpeg> cargo bench -p cibucan-ffmpeg --bench speed`; numbers in
  this crate's `benches/README.md`.
