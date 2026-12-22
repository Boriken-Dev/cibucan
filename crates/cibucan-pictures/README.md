# cibucan-pictures

[![License: MPL-2.0](https://img.shields.io/badge/license-MPL--2.0-blue.svg)](https://github.com/Boriken-Dev/cibucan/blob/main/LICENSE)

A still-picture engine for [cibucan](../cibucan), through the [`image`](https://crates.io/crates/image) crate. It
reads JPEG, PNG, WebP, GIF (the first picture) and BMP, scales, and writes JPEG, PNG and WebP (lossless). A picture is
one unit: its bytes are gathered whole, read, and the result given as one unit at the end.

## Features

- **Edges**: `decode` (`bytes` of a type it reads to `picture.frame` in `rgba8`), `scale` (holds `width` and `height`
  at most), `encode_jpeg` (holds `quality` at most), `encode_png`, `encode_webp`. Every edge joins the group
  `cibucan_pictures`, so a planned decode, scale and encode run as one stage and the pixels never cross.
- **A size limit**: `max_pixels` (100 million by default) is checked from the header, before any pixel is made.
- **Room for more readers**: each reader is a `Decoder` in a table; a HEIC or camera RAW reader joins by adding one,
  and the `decode` edge then takes its types.

## Quick start

```rust
use cibucan::model::{Described, Limit};
use cibucan::plan::{Request, Want, plan};
use cibucan::{BYTES, Step};
use cibucan_pictures::PicturesStep;

let step = PicturesStep::default();
let found = plan(&Request {
    have: vec![Described::new(BYTES).with("type", "image/png")],
    want: vec![Want::of(BYTES).holding(Limit::exactly("type", "image/jpeg")).holding(Limit::at_most("width", 640))],
    steps: vec![step.edges().expect("edges")],
    ..Request::default()
})
.expect("a way");
assert_eq!(found.stages.len(), 1); // decode, scale and encode_jpeg, joined
```

## Configuration

| field | default | what |
| --- | --- | --- |
| `max_pixels` | 100000000 | the most pixels a picture may have, read or made |
| `quality` | 85 | the JPEG quality when the plan holds none, 1 to 100 |

The plugin library (`plugin/`) offers `PicturesStep` with the id `cibucan_pictures`.

## License

MPL-2.0. The `image` crate and its codecs are MIT or Apache-2.0.
