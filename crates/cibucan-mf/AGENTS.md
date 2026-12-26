# cibucan-mf — API header

A step of the core's kind over Media Foundation's decoders and Direct3D 11. `unsafe` is denied but in the modules that
call the system (`mf/gpu.rs`, `mf/picture.rs`, `mf/system.rs`, `mf/transform.rs`); a test holds that list. Off Windows
it builds, offers no edge and says why.

```rust
pub struct MfConfig {
    pub device: Option<String>,   // `cibucan_media::surface::luid`'s text; None: the system's first adapter
    pub surfaces: u32,            // 10; 2..=32, else BAD_VALUE; `held` of the d3d11 pictures
    pub low_latency: bool,        // false
}
pub struct MfStep;                // Provider of Step, id "cibucan_mf"; Default, TryFrom<MfConfig>
impl MfStep { pub fn decoders(&self) -> &[Decoder]; }  // looked for once, on the first question; waits for drivers
#[non_exhaustive]
pub struct Decoder { pub codec: String, pub hardware: bool, pub name: Option<String>, pub layouts: Vec<String>, pub why: Option<String> }
pub const HARDWARE: &str = "decode.hardware";
pub const HARDWARE_D3D11: &str = "decode.hardware.d3d11";
pub const SOFTWARE: &str = "decode.software";
```

## Edges

Each takes `media.packets` with `medium = picture` and a `codec` found for it, and gives `picture.frame`. One edge is
opened at a time, on one input; a held limit is refused.

| edge | gives | needs | cost of a unit |
| --- | --- | --- | --- |
| `decode.hardware.d3d11` | `nv12` or `p010` on `d3d11` | Media Foundation, the adapter | 1 |
| `decode.hardware` | `nv12` or `p010` in memory | Media Foundation, the adapter | 1.5 |
| `decode.software` | `nv12` or `p010` in memory | Media Foundation | 4 |

`request::GIVE_HELD` is known, others are unsupported. It asks for `media.key_frame` (`moved::ASKS`, then `asking`).

## Contract

- **Packets**: `annexb`, or `length` with `length_size` or an `avcC`/`hvcC` in `setup`; AV1 as its low-overhead units.
  H.264 and HEVC with no `framing` and no `setup` are refused at the first packet that shows no start code.
- **Order**: pictures come out as shown, `start` and `length` those of their packets.
- **`width` and `height`** are the shown picture's, odd ones too: it is cut out of the coded one, so `visible` is absent.
  Only a picture that begins at an odd place, which colour at half size does not let be cut, comes whole, with
  `visible`. A `d3d11` receiver takes them from the description and not from the texture, which may be larger.
- **Pictures on the device** are copied there, out of the decoder's texture into one of the run's own, of one slice and
  the size described, one larger where that is odd, which shaders and the video processor read. The copy is queued
  before the unit is given, so it is ready for any work on the texture's own device. The device is multithread
  protected: hold `ID3D11Multithread` around any sequence on its context. A receiver on the same adapter may still have
  another device.
- **`held`** (`surfaces`) is kept: when so many units are out the run stops, and goes on when one is given back. A unit
  shared is one. Units outlive the run, and may be given back on any thread.
- **Colour**: the stream's headers win over the packets' description, field by field; what neither states is absent.
- **`GIVE_HELD`**: what is held comes out and the run goes on, but it may have forgotten what came before: the asker
  sends a unit marked `BEGINS` next. If it does not, AV1 goes on all the same; H.264 and HEVC skip to one that begins,
  ask for a key frame, and flag the first picture from there `GAP`.
- **Losing its place** (a `GAP`, a packet that cannot be read, 48 packets without a picture): packets are skipped to the
  next marked `BEGINS` or carrying a sequence header, and the first picture from there has `GAP`. Pictures a decoder
  left out without a word are noticed by the later ones that come: the next has `GAP`.
- **A picture its decoder marks corrupt** is left out: the next has `GAP`, and a key frame is asked for. So
  `PictureDetail::damaged` is 0 here, which says nothing: a decoder may conceal damage and not mark it.
- **A lent slot** gets the run's own unit, and the lent one goes back unwritten.
- **`Step::open_to`** is unsupported: no run is made on a device of the application's.
- **Errors**: unsupported for a codec, depth, chroma or size nothing here decodes, or an adapter that is not there;
  `BAD_VALUE` for a description or framing that is wrong, and at the end when packets came and no picture did; the
  adapter's loss ends the run with its reason.

## Gotchas

- Media Foundation decodes on the processor, into textures like the driver's, when the driver refuses a stream. A driver
  lists its configurations at sizes it does not decode, so only `CreateVideoDecoder` tells: a hardware edge refuses
  small pictures (below 96x96 on one Adreno) which `decode.software` takes.
- A decoder made again or let go leaves what its driver has not finished, and those pictures stay empty with no error:
  a new sequence is fed only once every picture before it has been copied out. Holding every texture a decoder has
  blocks it for ever, inside the system; so a run's pictures are in textures of its own.
- After damage a decoder may take whole packets, report no error, and never give their pictures, not even when drained
  at the end. The packets since the last key picture are kept until one of its pictures comes, and given to a new
  decoder if none does.
- On the processor the H.264 decoder leaves out the last columns and rows of a picture shown from inside the coded one:
  such a stream is refused there.
- A decoder may conceal damage and not mark it: such a picture comes out like any other.
- A coded picture larger than its raw self may be dropped by a driver, or come out empty, with no error.
- Opening waits up to 30 seconds for the system; dropping a run waits up to 5 for its thread, then leaves it.
- What a decoder of an extension writes to the standard error is its own.
