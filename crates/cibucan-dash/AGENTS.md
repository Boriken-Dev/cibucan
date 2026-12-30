# cibucan-dash — API header

A DASH outlet of the core's `Outlet` kind, and the manifest as a plain function. `unsafe` is forbidden; it depends on
`cibucan` and `cibucan-media`.

```rust
pub const ENTRY: &str = "manifest.mpd";
pub const FORMAT: &str = "application/dash+xml";
pub const TAKES: [&str; 3];                                    // video/mp4, audio/mp4, text/vtt
pub struct DashOutlet;                                         // Provider of Outlet, id "cibucan_dash"; Default
pub fn listed(item: &Item) -> Vec<&Rendition>;                 // chosen among first, then those beside them
pub fn manifest(item: &Item, cuts: &Cuts) -> Result<String, ProviderError>;  // cuts: of every listed rendition
```

`Cuts` is `cibucan_media::outlets::Cuts`, pieces by rendition id. The names of facts are `cibucan_media::facts`.

## What a host gives

- A rendition's `format` carries `codecs=`; its `facts` or tracks carry rates, sizes and languages. A bit rate is
  required of each, and codecs of pictures and sound: dash.js plays nothing of a manifest without them.
- `whole_start` (of a rendition of pictures or its picture track) where every piece is read whole from its own
  beginning, with no picture dropped.
- A rendition's `tracks` say what its pieces hold: list them always. One that holds pictures and sound is left out
  (`cibucan-hls` takes it). With no track listed, the format's type alone says what it holds, so a rendition of more
  than one kind is taken for one and no error says so: pictures and sound in `video/mp4` are listed as pictures,
  which dash.js refuses.
- Sound and text apart from the pictures are renditions of their own, named in the picture rendition's `beside`.
- A live item: `now_unix_ms` and `zero_unix_ms` (without either: unsupported); `even_ms` for a count; `part_ms` for
  pieces served as they are made; `clock` for `UTCTiming`; `aim_ms` where the host cuts at the first place it can from
  then on, or the first pieces, often longer, are what a player's delay is planned by for as long as it plays.
- With `part_ms`, `Making::length_ms` where the host knows how long the piece being made will be: the item is then
  listed from its first part on. `ahead_ms` names those after it. Name none a client could ask for that never
  comes; a length that turns out otherwise is put right by the next manifest.
- With `part_ms`, a host answers `Piece` for the piece being made and the one after it by sending it as it is made.

## Answers

- An item with nothing in a format it takes, one that has pictures and no rendition of them, in such a format, that
  holds them without sound, or a listed rendition without a bit rate or, but for text, codecs: unsupported, each
  saying which in its message. Any option: bad value.
- A name it did not write and a part: missing. A piece that is not listed: missing, except of a live item the next
  (`Later` where `even_ms` is, `Piece` where `part_ms` is) and with `part_ms` the one after.

## Readers

- dash.js refuses a representation that holds pictures and sound, and FFmpeg's demuxer (7.1) takes its sound for
  pictures and loses it: hence they are listed apart.
- FFmpeg's DASH demuxer ends its input when the first representation it reads ends.

## Choices

- `startWithSAP="1"` is on a set of pictures only when every rendition listed in it has `whole_start`, and on no set
  where a piece's first part does not begin; else the attribute is left out. A set without pictures needs no
  `whole_start`.
- A rendition of sound alone that nothing names beside it is listed only for an item with no pictures at all: a film
  is refused rather than listed as its sound.
- A rendition counts by number when every piece is `even_ms` long, in step, and on one count with the period's
  beginning; else it has a timeline.
- With `Making::length_ms` and no count, the timeline has the pieces there are, the one being made and those of
  `ahead_ms`, each by itself. It is read again after half of what is named past the next piece, or a part where
  that is longer. `timeShiftBufferDepth` is no less than what is named ahead.
- Without parts a player is told to stay behind by three pieces, or by the longest listed and one more where that is
  more. A piece is taken to be `even_ms` long, else `aim_ms`, else the middle length of those listed.
- A live manifest is one period from the last jump of the clock, its id the zero of that clock: a new clock is a new
  period.
- Renditions do not begin a new clock at one moment. One whose zero is older than the newest by more than its usual
  piece length is left out of the manifest until its own clock has begun again; its names answer as before. A closer
  zero is the same clock, measured apart. A rendition with nothing to list yet does not date the manifest.
