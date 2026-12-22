# cibucan-text — API header

A step of the core's kind over lines of text. `unsafe` is forbidden; no dependency beyond the core.

```rust
pub const LINES: &str = "text.lines";
pub mod property { pub const KEY: &str = "key"; pub const SEPARATOR: &str = "separator"; }
pub const TYPES: [&str; 3];                      // the types of bytes `lines` reads
pub struct TextConfig { pub max_line: u32 /* 65_536 */, pub room: u32 /* 256 */, pub max_keys: u32 /* 64 */ }
pub struct TextStep;                             // Provider of Step, id "cibucan_text"; Default, From<TextConfig>
```

Edges: `lines` (`bytes` → `text.lines`), `split` (`text.lines` → `text.lines`, the output `repeats`), `join`
(`text.lines` → `bytes` of `text/plain`). A run runs one edge and takes one flow.

## How `split` behaves

- The first line's key names output 0; a new key adds an output at the end, and the next `pull` reports
  `moved::CHANGED`; the host reads `outputs()` and `describe(at)` again.
- Lines of a key wait in its lane when its reader is slow; `offer` takes no more when any lane is full (it keeps the
  rest of the batch in place), so a slow reader of one key holds back the input, never loses a line.
- Ending: when the input ends every lane ends once drained.

## Choices

- Outputs appear as they are found rather than declared up front: the core's `Output::repeats` says so in the plan,
  and a second language only has to watch `CHANGED`, which it already does for descriptions.
