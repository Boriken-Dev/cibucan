# cibucan-pictures — API header

A step of the core's kind over the `image` crate. `unsafe` is forbidden.

```rust
pub struct PicturesConfig { pub max_pixels: u64 /* 100_000_000 */, pub quality: u8 /* 85 */ }
pub struct PicturesStep;  // Provider of Step, id "cibucan_pictures"; Default, new(config), TryFrom<PicturesConfig>
pub const GROUP: &str = "cibucan_pictures";                 // every edge joins it
pub const WRITES: [(&str, &str); 3];                        // (type, edge) it writes
pub trait Decoder: Send + Sync + Debug {
    fn types(&self) -> &[&'static str];
    fn decode(&self, bytes: &[u8], max_pixels: u64) -> Result<RgbaImage, ProviderError>;
}
pub struct ImageDecoder;                                    // JPEG, PNG, WebP, GIF, BMP
pub fn decoders() -> Vec<Box<dyn Decoder>>;                 // this build's table
```

## Edges

| edge | takes | gives |
| --- | --- | --- |
| `decode` | `bytes`, `type` one of the decoders' | `picture.frame`, `layout = rgba8` |
| `scale` | `picture.frame` in `rgba8` | the same, obeying `width` and `height` at most (the shape is kept) |
| `encode_jpeg` | `picture.frame` in `rgba8` | `bytes` of `image/jpeg`, obeying `quality` at most; lossy |
| `encode_png`, `encode_webp` | `picture.frame` in `rgba8` | `bytes` of the type; WebP is written lossless |

An open must begin with `decode` and end with an encode edge: the picture is one unit in, one unit out, and the
frame never leaves the step. A flow ends its output with `moved::CHANGED` once the description is known.

## Choices

- One unit per picture, not tiles: the `image` crate reads a whole picture. Tiles would come with a reader that gives
  them, as further edges; the form stays `picture.frame`.
- A `Decoder` table, not a feature per format: a second language loading the plugin sees only the edges, and a new
  reader changes `decode`'s accepted types and nothing else.
