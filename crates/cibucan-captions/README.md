# cibucan-captions

The captions a broadcast carries inside its picture, read out of a
transport stream as words. North American television sends its captions
as pairs of bytes beside each picture (CEA-608 and CEA-708, carried as
ATSC A/53 describes); a player that decodes the picture may or may not do
anything with them. This reads them without decoding any picture.

## Features

- **Transport stream in, words out** — `Captions::push` takes the stream
  as it arrives, cut anywhere, and answers what is on each service's
  screen every time it changes, with the time on the stream's own clock.
- **Or pictures** — `Captions::picture` takes the pictures of a program
  that has the stream apart already.
- **Both kinds of caption** — the four services of CEA-608 (`cc1` to
  `cc4`) and up to sixty-three of CEA-708 (`dtv1` on), all read at once.
- **MPEG-2 and H.264** — the `GA94` block is found in the user data of an
  MPEG-2 picture and in a message of supplemental information of an
  H.264 one.
- **In the order shown** — pictures are sent out of the order they are
  shown in; their pairs are put back in it before they reach a screen.
- **Each layer by itself** — the stream's pictures (`ts`), a picture's
  pairs (`picture`), a CEA-608 screen (`cea608`) and CEA-708 packets
  (`cea708`) are usable apart.

What is kept is words and the rows they are on. Colours, fonts, positions
across a row and the timing of fades are not. Only the first program of a
stream is read, and only captions carried in the picture: teletext and
DVB subtitles are other things.

## Installation

```toml
[dependencies]
cibucan-captions = { git = "https://github.com/Boriken-Dev/cibucan", rev = "<commit>" }
```

No feature flags and no dependencies.

## Quick start

```rust,ignore
use std::io::Read;
use cibucan_captions::{Captions, Service};

let mut captions = Captions::new();
let mut chunk = vec![0u8; 64 * 1024];
loop {
    let read = input.read(&mut chunk)?;
    if read == 0 {
        break;
    }
    for caption in captions.push(&chunk[..read]) {
        if caption.service == Service::Cc(1) {
            println!("{:8.3}  {}", caption.time_ms as f64 / 1000.0, caption.lines.join(" | "));
        }
    }
}
```

At the stream's end `captions.finish()` answers what its last pictures change: a few are held until it is known that
none is shown before them.

The same as a program, for a stream on standard input:

```bash
curl -s http://192.0.2.50:5004/auto/v4.1 | cargo run -p cibucan-captions --example captions
```

## API overview

| Module | Purpose |
| --- | --- |
| root | `Captions`, `Caption`, `Service` |
| `ts` | `Pictures`: the pictures of a stream's first program, each with the time it is shown at |
| `picture` | `all`, `pairs`: the caption pairs beside one picture |
| `cea608` | `Screen`: what a run of pairs puts on a screen of fifteen rows |
| `cea708` | `Packets`: packets, services and windows |

The full surface is in
`AGENTS.md` beside this file.

## License

MPL-2.0.
