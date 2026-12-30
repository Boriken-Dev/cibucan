# cibucan-cast

[![License: MPL-2.0](https://img.shields.io/badge/license-MPL--2.0-blue.svg)](https://github.com/Boriken-Dev/cibucan/blob/main/LICENSE)

The Cast v2 protocol: the message channel to a Google Cast device and the messages of its default media receiver. It
knows nothing of [cibucan](../cibucan)'s kinds; [cibucan-chromecast](../cibucan-chromecast) is the receiver provider
on it.

## Features

- **A blocking channel** over TLS, every read and write under a deadline, with no async runtime and no thread.
- **Bounded**: a message is at most 64 KiB, a longer or broken one is refused before memory is taken for it, and half a
  message is kept across a timeout.
- **Messages as types**: the requests of the connection, heartbeat, receiver, media and discovery namespaces, and the
  replies, with what is not known passed over.
- **Nothing to leak**: no error carries the peer's words, and no body shows in `Debug`.

## Security

A Cast device shows a certificate of its maker's own, which no system trusts. The channel checks that the peer holds
the key it showed, so the connection is encrypted, but **who the peer is stays unproven**: the protocol's device
authentication is not done here. Whoever can stand between a program and its device can read what is sent, addresses
and their tickets included.

## Sources

The envelope is the [Cast channel message](https://chromium.googlesource.com/openscreen/+/refs/heads/main/cast/common/channel/proto/cast_channel.proto);
the media messages are those of Google's [media playback messages](https://developers.google.com/cast/docs/media/messages).

## License

MPL-2.0.
