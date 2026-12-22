# cibucan — API header

The converter contract: a Guatiao kind any engine implements, the models that cross it, formats as MIME types, open
limits, and a pure planner of every way a client can have an item. It names no engine and no single medium. It is
written against `core` and `alloc`; `unsafe` is forbidden. Feature `testing`: the contract suite and two mock engines.

## Kinds

```rust
// kind "cibucan_converter"
pub trait Converter: Send + Sync {
    fn abilities(&self) -> Result<Abilities, ProviderError>;          // what it can do here, now
    fn open(&self, spec: Spec) -> Result<Object<dyn Session>, ProviderError>;
    fn notices(&self) -> Result<Vec<Notice>, ProviderError> { Ok(vec![]) }
}
// object kind "cibucan_session"
pub trait Session: Send {
    fn poll(&mut self, interest: u32, timeout_ms: u32) -> Result<u32, ProviderError>; // readiness bits
    fn read(&mut self, dst: &mut [u8]) -> Result<i64, ProviderError>;
    fn write(&mut self, src: &[u8]) -> Result<i64, ProviderError>;
    fn end_input(&mut self) -> Result<(), ProviderError>;   // no more input; output finishes
    fn info(&mut self) -> Result<SessionInfo, ProviderError>;
    fn close(&mut self) -> Result<(), ProviderError>;       // ends now
    fn again(&mut self, begins_at: u64) -> Result<(), ProviderError>; // default: unsupported
}
pub mod readiness { READABLE = 1, WRITABLE = 2, ENDED = 4, AGAIN = 8 }
pub const PREFIX: &str = "cibucan";   // every kind and crate of the family begins with it
pub const KINDS: &[Describe];               // for kind_document: include/cibucan.kinds.json
```

`AGAIN`: the session wants its input again from `SessionInfo::again` (a `Range` on the item's clock); the host calls
`again(start)` and writes from there. Only a session whose spec said `StreamSpec::input_again` asks.

## Models

- `Abilities { engine, abilities: Vec<Ability>, failed: Vec<DeviceFailure>, why: Option<String> }`: `why` is set
  exactly when `abilities` is empty.
- `Ability { from, to, limits: Vec<String>, options: Option<Value>, seek, streaming, lossless, devices, cost }`.
  `from` may be a pattern (`video/*`); codecs in `to` are what it writes; a lossless ability listing none keeps the
  input's.
- `Device { id, name, kind, decodes, encodes, at_once }`, `kind` in `device_kind` (`software`, `hardware`).
- `DeviceFailure { device, tried, reason }`, `Cost { cpu, ratio = 1.0, latency_ms }`.
- `Spec { from, to, limits, range: Option<Range>, device, options, stream: Option<StreamSpec> }`.
- `StreamSpec { input: StreamInfo, keep_clock, starts_at_ms, fragment_ms, deinterlace, picture, picture_track,
  sound_track, every_sound, downmix, input_again }`; `StreamInfo { width, height, rate_kbps, frame_rate, interlaced,
  has_picture }`.
- `Media { format, properties: Limits }`, `SessionInfo { output: Media, device, again: Option<Range> }`,
  `Notice { component, version, license, text }`.
- `seek`: `none`, `by_input`, `by_time`, `by_units`. `downmix::STEREO` is ITU-R BS.775.

## Formats and limits

- `formats::Format::parse(text)`, `with_codecs(essence, families)`, `essence()`, `top()`, `codecs()`,
  `codecs_or_implied()`, `covers(&Format)`, `covers_essence(&str)`; `Display` writes it back. Codec families follow
  FFmpeg's names (`formats::codec::H264 = "h264"`); `family_of("avc1.640028") == "h264"`, `tag_of("h264") == "avc1"`,
  `medium_of`, `implied_codec`. Well-known essences in `formats::known`.
- `limits::Limits` (a sorted map of names to `u64`): `new`, `with`, `get`, `set`, `remove`, `names`, `tightest`.
  Well-known names: `MAX_WIDTH`, `MAX_HEIGHT`, `MAX_EDGE`, `MAX_RATE_KBPS`, `MAX_FRAME_RATE` (thousandths),
  `MAX_CHANNELS`, `MAX_SAMPLE_RATE`, `QUALITY` (1 to 100); `measure(name)` says which `property` and medium.
- `Range { axis, start, end }`, `axis` in `limits::axis` (`time` in ms, `units`, `bytes`).
- `check_limits(&Ability, &Spec)`: `bad value` naming the first limit the ability does not hold. `unknown_limit`.
- `ability_for(&[Ability], &Spec) -> Option<&Ability>`.
- `error::{unsupported, not_found, bad_value, busy, gone, internal, is_unsupported, is_busy}`.

## Planner

`plan(&Request) -> Result<Vec<Way>, PlanError>` with `Request { input: Media, accepts: Vec<Accept>, limits, engines:
Vec<Abilities> }` and `Accept { format, limits }`. Pure: the same request gives the same ways. The original is always
in the answer (`route::ORIGINAL`), marked `accepted` or not; then repackaged (`route::CONTAINER`) and converted
(`route::CONVERTED`) ways. A limit the item meets changes nothing. Order: accepted first, then fewest changes, lossless,
the client's liking, hardware over software for the same output, cost. `Way { route, accepted, output, changes, engine,
ability, device, hardware, lossless, cost, spec }`; `first_conversion(&[Way])`, `describe(&Way)`.

## Testing (feature `testing`)

- `testing::drive(&mut dyn Session, input, within) -> Result<Vec<u8>, String>`.
- `testing::suite::converter(&dyn Converter, &Case) -> Report`; `Case { spec, input, within }`; `Report::{is_ok,
  failures, broke, assert_ok}`; `UNKNOWN_LIMIT`; `refuses_limit(&ProviderError, name)`.
- `testing::mocks::MockStreams` (streams, with a software and a hardware device), `MockPictures` (pictures to PGM,
  its own limit `MAX_BYTES`), `Copying::new(output, device, room)`, `Picture`, `pixmap(w, h)`.
