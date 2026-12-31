# cibucan-chromecast

[![License: MPL-2.0](https://img.shields.io/badge/license-MPL--2.0-blue.svg)](https://github.com/Boriken-Dev/cibucan/blob/main/LICENSE)

Google Cast devices as [cibucan](../cibucan) receivers: find them, hand one the address of an item, and control what it
plays through its default media receiver.

## Features

- **Finding** over multicast DNS (`_googlecast._tcp`), in the `mdns` feature, started by the first `found`. A device
  that says goodbye, or is not heard of for its time, goes.
- **By address**: `add` asks the device at a typed host who it is, with a time limit, and needs no search.
- **A search of your own**: hand in each resolved record with `heard` and take it back with `lost`, or give the
  provider your `ServiceDaemon`.
- **Sessions**: load, play, pause, seek, the newest point of a live item, volume, mute, subtitles and stop; what
  others do with the device is told; a link that drops is made again without disturbing what plays.
- **No runtime**: calls are synchronous. A search and each session have a thread of their own, ended when dropped.

## Use

Behind a host, load the plugin library (`plugin/`): it offers `cibucan_chromecast`, of the core's receivers kind, and
searches. As a library, the same provider is an ordinary value:

```rust,no_run
use cibucan::receivers::{Media, Receivers, RemoteEvents, RemoteState};
use cibucan_chromecast::Chromecast;

struct Watching;
impl RemoteEvents for Watching {
    fn changed(&mut self, state: RemoteState) -> Result<(), cibucan::guatiao::library::ProviderError> {
        println!("{:?}", state.phase);
        Ok(())
    }
    fn away(&mut self, reason: &str) {
        println!("{reason}");
    }
    fn back(&mut self, state: RemoteState) -> Result<(), cibucan::guatiao::library::ProviderError> {
        self.changed(state)
    }
    fn gone(&mut self, reason: &str) {
        println!("{reason}");
    }
}

# fn main() -> Result<(), cibucan::guatiao::library::ProviderError> {
let cast = Chromecast::default();
let device = cast.add("192.168.9.20")?;
let mut session = cast.open(&device.id, Watching.into_object())?;
session.load(Media {
    address: "https://media.example/film.mp4".into(),
    format: "video/mp4".into(),
    ..Media::default()
})?;
# Ok(())
# }
```

## What a device takes

Each entry of a receiver's `takes` is read from its model's name, as Google's
[supported media](https://developers.google.com/cast/docs/media) lists it, and is marked `not_sure`. Several
generations call themselves "Chromecast" and get the oldest one's limits. Dolby sound is not listed: whether it plays
depends on the television or amplifier behind the device, which it does not tell. AAC is listed with two channels at
most: a SHIELD loads six and then stops with an error. A device does not say why it refused a load:
a refusal with no error code is reported as the format's, so that a host tries its next one.

## What a host must know

- **The device is not proven.** A Cast device's certificate is one no system trusts, and device authentication is not
  done. The connection is encrypted, but whoever can stand in the device's place on the network receives the address
  you load, ticket and all, and can fetch that item while the ticket lasts, and can report any state. Make a ticket
  open that one item and nothing else.
- **Adding an address makes the program connect there.** Let only whoever may configure the program add one.
- **The device fetches the address itself.** It must reach it, over a certificate it trusts if it is HTTPS. HLS, DASH
  and subtitle addresses need CORS headers that allow the receiver's page.
- **The device at an address is asked who it is** on every connection, before anything else is said to it: an address
  that another device has now is passed over. What it answers is not proven.
- **`load` returns once the device says it has the load**, which it does at once; playing, or a refusal of the
  format, is told later as states. A receiver just started is loaded once it answers, a load with no word in 5 s is
  sent once more, and after 30 s (`load_timeout`) the call answers busy while the item stands as loading.
- **A device that sleeps is woken by a load**, television and all. It can refuse the first launch as it wakes, which
  is tried once more.
- **A paused load stands at the item's oldest point.** PLAY on a live item then goes to the newest one and fills the
  buffer anew, 2 to 9 s until the picture moves, however far behind it was loaded. While a buffer fills the phase is
  `Waiting`.
- **A start behind the newest point is sought once the device says where that is**, and a second time where the
  device moved off it.
- **The place is asked for every 5 s** while an item is on, and after a play, pause or seek: a device tells nothing
  while nothing else changes. `state` has the newest; the events are not told of a place that only moved.
- **Multicast search stays within one network.** A device of another is added by its address.
- **What the network announces is bounded**: at most 256 devices heard of, and 8 instance names for one. Those added
  by address are always kept.
- **The host's id for an item** goes to the device in the item's `customData` (at most 256 bytes). A device that does
  not give it back leaves a later session without it.
- **A device whose volume is fixed has no mute either**: `can` offers neither.
- **Its limits**: nothing is queued (`next` is unsupported); a range's end is not kept (`ends_at` is false); only text
  tracks are given beside an item; no point of a stream is dated (`shown_unix_ms` is empty), so a start at a time of
  day is taken as that far behind the newest point, by this machine's clock.
- **Events** come from a session's thread. Do not call that session from inside them: `state` answers there, the rest
  is refused as busy.

## Features of the crate

| feature | adds |
| --- | --- |
| `mdns` | the search for devices, by [mdns-sd](https://crates.io/crates/mdns-sd) |

Without it, `found` lists what was added or handed in, and says that it cannot search.

## License

MPL-2.0.
