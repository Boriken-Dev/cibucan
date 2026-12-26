# cibucan-captions — API header

The public surface of `cibucan-captions`: CEA-608 and CEA-708 captions
read out of a transport stream as words, with no picture decoded.
Current with the crate it ships beside.

No feature flags and no dependencies.
MSRV 1.89. `#![forbid(unsafe_code)]`. Reads no environment variable.
Nothing blocks and nothing fails: every function takes bytes and answers
what they complete.

```rust
pub mod cea608; pub mod cea708; pub mod picture; pub mod ts;
```

## Captions

```rust
// Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord; Default: Cc(1)
pub enum Service {
    Cc(u8),        // CEA-608, 1 to 4
    Dtv(u8),       // CEA-708, 1 to 63
}
impl Display for Service;                    // "cc1", "dtv2"
impl FromStr for Service { type Err = (); }  // the same names; a number out of range is an error

pub struct Caption {                         // Debug, Clone, Default, PartialEq, Eq
    pub time_ms: u64,                        // on the stream's own clock
    pub service: Service,
    pub lines: Vec<String>,                  // rows that have anything, top to bottom; empty: cleared
}

pub struct Captions { .. }                   // Debug, Default
impl Captions {
    pub fn new() -> Captions;                // has seen nothing
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Caption>;
    pub fn picture(&mut self, codec: ts::Codec, time_90k: u64, data: &[u8]) -> Vec<Caption>;
    pub fn finish(&mut self) -> Vec<Caption>;    // at the stream's end: what the last pictures change; begins anew
}
```

- `picture` is for whoever has the stream apart already: pictures in the
  order they are sent in, each with when it is shown and its bytes as the
  stream has them. H.264 is NAL units after start codes, not after their
  lengths, as MP4 has it. A reader is given one or the other, not both.
- `push` takes the next bytes of a transport stream, cut anywhere, and
  answers every change of what is on a service's screen that they
  complete, in the order they happen. Most calls answer nothing.
- A `Caption` is the whole screen of its service from `time_ms` on, not
  what was added to it. A screen that was cleared is a `Caption` with no
  lines; a screen never written on is never reported.
- `time_ms` is the picture's presentation time divided down from the
  90 kHz clock. Only differences mean anything, and it wraps when the
  stream's clock does.
- Six pictures are held to be put in the order they are shown in, so a
  change is answered a few pictures after its bytes arrived, and what the
  last six pictures of a stream carry is never answered.
- Of the CEA-608 services, `cc1` and `cc2` are the two channels of the
  first field and `cc3` and `cc4` those of the second. By custom the
  programme's own language is `cc1` and a second language `cc3`; `dtv1`
  and `dtv2` are the same two again.

## ts

```rust
pub enum Codec { Mpeg2, H264 }               // non_exhaustive; Debug, Clone, Copy, PartialEq, Eq
pub struct Picture {                         // Debug, Clone, PartialEq, Eq
    pub codec: Codec,
    pub time_90k: u64,                       // when it is shown; the picture before's, for one that does not say
    pub data: Vec<u8>,                       // the start of the picture: what describes it
}
pub struct Pictures { .. }                   // Debug, Default
impl Pictures {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Picture>;   // the pictures these bytes complete
    pub fn finish(&mut self) -> Option<Picture>;            // the one still open, at the stream's end
}
```

Packets of 188 bytes. The picture stream is the one the first program's
map names, when it is MPEG-2 or H.264. Bytes out of step are skipped to
the next sync byte. Only the start of each picture is kept: what
describes a picture, captions among it, comes before the picture itself.

## picture

```rust
pub enum Kind { FieldOne, FieldTwo, PacketStart, PacketData }   // Debug, Clone, Copy, PartialEq, Eq
pub struct Pair { pub kind: Kind, pub first: u8, pub second: u8 }   // the same derives
pub fn all(codec: Codec, picture: &[u8]) -> Vec<Pair>;          // every pair, in the order sent
pub fn pairs(codec: Codec, picture: &[u8]) -> Vec<(u8, u8)>;    // those of the first field alone
```

`picture` is a `ts::Picture::data`. `FieldOne` carries `cc1` and `cc2`,
`FieldTwo` carries `cc3` and `cc4`, and `PacketStart` then `PacketData`
are a CEA-708 packet two bytes at a time.

## cea608

```rust
pub struct Screen { .. }                     // Debug, Clone; Default: the first channel
impl Screen {
    pub fn of(second: bool) -> Screen;       // the first channel of a field, or its second
    pub fn take(&mut self, first: u8, second: u8) -> bool;   // whether what is shown may have changed
    pub fn lines(&self) -> Vec<String>;      // rows that have anything, top to bottom
}
```

`take` is given a pair as it was sent, parity bits included, and every
pair of the field: a screen ignores what is for the field's other
channel. A command sent twice counts once.

## cea708

```rust
pub struct Packets { .. }                    // Debug, Default
impl Packets {
    pub fn start(&mut self, first: u8, second: u8) -> Vec<u8>;   // the first two bytes of a packet
    pub fn more(&mut self, first: u8, second: u8) -> Vec<u8>;    // two more
    pub fn lines(&self, service: u8) -> Vec<String>;             // the rows of its visible windows
}
```

Both answer the numbers of the services whose words changed: `start` for
the packet before the one it begins, `more` when its bytes were the
packet's last. Colours, fonts, edges and the timing of fades are passed
over by their length.

## Gotchas

- **A stream with no captions answers nothing, for ever**: there is no
  way to tell "none yet" from "none at all" but waiting.
- **One `Captions` per stream.** It keeps the stream's tables, the pictures
  held and every screen: after a change of channel, start a new one.
- **`Screen::take` returning `true` is "may have changed".** Compare
  `lines()` with what was last shown before treating it as a change;
  `Captions` does.
- **Text is rows of characters.** A row keeps its words and not the
  column it began at.
