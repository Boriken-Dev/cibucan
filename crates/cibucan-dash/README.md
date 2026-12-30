# cibucan-dash

[![License: MPL-2.0](https://img.shields.io/badge/license-MPL--2.0-blue.svg)](https://github.com/Boriken-Dev/cibucan/blob/main/LICENSE)

DASH for [cibucan](../cibucan): an outlet that writes the manifest of an item and says what each name below its address
is. It opens no socket and holds no piece: the host lists its pieces, makes them and sends them.

## Features

- **Whole items**: a static manifest with its length and a `SegmentTimeline` of every piece, made or not, each of the
  length it has. A clock that began again starts another period. Fragmented MP4 and WebVTT pieces.
- **Several renditions**: representations in adaptation sets; pictures and sound apart, side by side, and text
  beside them, a set a language. A rendition that holds pictures and sound in one is left out, as dash.js refuses it.
  `segmentAlignment` only where the pieces show it. An item whose pictures cannot be listed apart from sound is
  refused, not listed as its sound.
- **Nothing made up**: what a rendition does not say is left out. Each needs a bit rate, which the format requires, and
  its codecs (text aside), without which dash.js plays nothing.
  `startWithSAP` is said of pictures only where the host states `whole_start`, that every piece is read whole from
  its own beginning.
- **Live items**: counted by number where the host holds to one length (`even_ms`), else as a timeline; `UTCTiming`
  from the item's clock. A rendition whose clock has not yet begun again, when another's has, waits until it has.
- **Parts**: `availabilityTimeOffset` and `ServiceDescription`, for pieces the host serves as they are made.
- **From the first part**: where the host says how long the piece being made will be, it is listed before any is
  whole, with as many after it as the host names.
- **Strict names**: only a name it wrote is the manifest or a piece; every other is missing.

## Use

Behind a host, load the plugin library (`plugin/`): it offers `cibucan_dash`, of the core's outlet kind. Without one,
the manifest is a plain function over the same models:

| function | gives |
| --- | --- |
| `listed(item)` | the renditions the manifest names |
| `manifest(item, cuts)` | the manifest, from the pieces of every listed one |

A host lists the `tracks` of every rendition. With none listed, the outlet goes by the format's type alone, so a
rendition that holds more than one kind of track is taken for one kind and no error says so: pictures and sound in
`video/mp4` are then listed as pictures, which dash.js refuses.

## Names

| name | what |
| --- | --- |
| `manifest.mpd` | the entry |
| `<rendition>/start.mp4` | what every piece of fragmented MP4 needs first |
| `<rendition>/seg-<number>.<m4s or vtt>` | a piece |

`<rendition>` is the rendition's id with every byte but ASCII letters, digits and `-` written `_xx`. Every name is
written with the item's query and then the rendition's own. In a manifest a `$` of a query is written `%24`.

## License

MPL-2.0.
