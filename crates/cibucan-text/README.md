# cibucan-text

[![License: MPL-2.0](https://img.shields.io/badge/license-MPL--2.0-blue.svg)](https://github.com/Boriken-Dev/cibucan/blob/main/LICENSE)

A text engine for [cibucan](../cibucan): bytes to lines, lines split by a key into as many flows as there turn out to
be keys, and lines back to bytes. It shows a step with one input and outputs that nobody knows before it runs.

## Features

- **`lines`**: `bytes` of `text/plain`, `text/csv` or `text/tab-separated-values` to `text.lines`, a line a unit,
  without its ending.
- **`split`**: each line goes to the flow of its key (the text before the `separator` byte, `,` by default). The
  first key takes output 0; each new key opens a further output, announced with `moved::CHANGED`, and its
  description says its `key`.
- **`join`**: lines back to `bytes` of `text/plain`, each ending in a newline.
- **Bounded**: a line longer than `max_line` fails the run rather than being cut; one key more than `max_keys` fails
  it too. Lines come from the run's own pool: a running split allocates per new key, never per line.

## Configuration

| field | default | what |
| --- | --- | --- |
| `max_line` | 65536 | the longest line, in bytes |
| `room` | 256 | lines a run holds at once, per output |
| `max_keys` | 64 | the most outputs one split makes |

The plugin library (`plugin/`) offers `TextStep` with the id `cibucan_text`.

## License

MPL-2.0.
