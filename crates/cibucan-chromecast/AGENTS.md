# cibucan-chromecast — API header

Google Cast devices as the core's `Receivers` kind. `unsafe` is forbidden; it depends on `cibucan`, `cibucan-cast` (the
protocol) and `cibucan-media`. Feature `mdns` (off by default) adds the search; `plugin/` turns it on.

```rust
pub const SERVICE: &str = "_googlecast._tcp.local.";
pub struct Chromecast;          // Provider of Receivers, id "cibucan_chromecast"; Default = builder().build()
Chromecast::builder() -> Builder;
fn heard(&self, record: &Record) -> Result<(), ProviderError>;     // a record of the caller's own search
fn lost(&self, name: &str);                                         // the instance's full name
// and `cibucan::receivers::Receivers`: describe, found, watch, add, open

pub struct Builder;             // build() -> Chromecast
  .answer_timeout(Duration)     // 5 s: a connection, a request
  .load_timeout(Duration)       // 30 s: the answer to a load
  .ping_every(Duration)         // 5 s
  .silence_limit(Duration)      // 15 s without a word: away
  .give_up_after(Duration)      // 5 min away: gone
  .search(bool)                 // true: the first `found` searches
  .daemon(mdns_sd::ServiceDaemon)                                   // feature `mdns`
pub struct Record { name: String, addresses: Vec<IpAddr>, port: u16, txt: BTreeMap<String, String>,
                    ttl: Option<Duration> }                         // Default
impl From<&mdns_sd::ResolvedService> for Record;                    // feature `mdns`
pub struct Address;             // FromStr: a host and an optional port (8009); From<SocketAddr>; Display
pub use mdns_sd;                                                    // feature `mdns`
```

## Contract

- `add` takes a host or an IP address and an optional port, nothing else. It connects and asks who is there. An added
  device stays listed for as long as the provider lives; a host keeps the addresses and adds them again.
- A record's `id` is the receiver's id (32 hex digits are written small, without dashes), `fn` its name, `md` its
  model, `ca` its capabilities, `rs` what it is busy with. A record without an id or a name is passed over.
- `open` launches and stops nothing. It returns once the device said what it is doing.
- Each connection first asks `GET_DEVICE_INFO` and goes on only where `deviceId` is the receiver's id in the same
  form; else that address is passed over (`open`: not found; reconnecting: still away).
- At most 256 heard devices and 8 instance names an id are kept; the rest are passed over. Added ones stay.
- `load` starts the default media receiver where it does not run, and returns when the device first answers the load.
  With no answer within `load_timeout` it is busy, the state stays `loading`, and what the device says later wins. A
  later failure is a state. A refusal for the format is unsupported, and the state says why. `next` is unsupported.
- `Media::paused` sends `autoplay: false`. `Media::id` goes in `customData.cibucanItemId` (over 256 bytes: bad value).
- While away, calls are busy and `state` errs busy. After `gone`, both say gone. `leave(true)` stops the default media
  receiver, or else the media that plays.
- `shown_unix_ms` is always none. `can` follows the commands the device says it takes.
- `Track` chooses among the tracks of the state; `kind` is `text`, `sound` or `picture`.

## Gotchas

- The device's certificate proves nothing about who it is (`cibucan-cast`): a loaded address can be read by whoever
  stands in its place.
- A second browse of `_googlecast._tcp` on one `ServiceDaemon` takes the first browser's events: a program that
  browses it itself uses `heard` and `.search(false)`.
- Without `mdns`, `found` says `looking: false` with `NotSupported`; with `search(false)`, no reason.
- A link-local IPv6 address of a record is left out: a record does not say through which interface.
- A test turns the search off (`.search(false)`), so that nothing is asked of the network.
