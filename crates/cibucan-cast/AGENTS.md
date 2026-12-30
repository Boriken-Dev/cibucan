# cibucan-cast — API header

The Cast v2 protocol: a synchronous channel and the messages on it. `unsafe` is forbidden; it adds no runtime, no
thread and no feature, and depends on no cibucan crate. `coqui_sslcontext` is re-exported.

## `channel`

```rust
pub struct Channel;
Channel::connect(tls: &Tls, address: SocketAddr, deadline: Instant) -> Result<Channel, Error>;
fn sender(&self) -> &str;                                              // this end's id, "sender-<local port>"
fn send(&mut self, namespace: &str, destination: &str, body: &Value, deadline: Instant) -> Result<(), Error>;
fn receive(&mut self, deadline: Instant) -> Result<Packet, Error>;     // keeps half a message across a Timeout
pub struct Packet { source, destination, namespace: String, body: Option<Value> }  // None for a binary payload
pub enum Error { Timeout, Link, Tls, Message }                         // carries nothing the peer said
pub const MAX_MESSAGE: usize = 64 * 1024;
pub const CONNECTION, HEARTBEAT, RECEIVER, MEDIA, DISCOVERY: &str;     // the namespaces
pub const PLATFORM: &str = "receiver-0";
```

- `connect` checks that the peer holds the key of the certificate it showed, and nothing about who that is.
- A body sent is a JSON object. After `Message`, `Link` or a failed `send`, drop the channel.

## `message`

```rust
pub const DEFAULT_MEDIA_RECEIVER: &str = "CC1AD845";
pub enum Request { Connect, Close, Ping, Pong, GetStatus, GetDeviceInfo, Launch { app_id }, SetVolume { volume },
    Stop { session_id, media_session_id }, Load { media, autoplay, current_time }, Play, Pause, Seek,
    EditTracksInfo { media_session_id, active_track_ids } }
fn body(&self, request_id: Option<u32>) -> Value;
pub enum Reply { Ping, Pong, Close, ReceiverStatus(ReceiverStatus), MediaStatus(Vec<MediaStatus>),
    LoadFailed(Option<u32>), LoadCancelled, LaunchError, Invalid, Error(Option<u32>), DeviceInfo(DeviceInfo) }
Reply::read(body: &Value) -> Option<(u32, Reply)>;    // the requestId answered, 0 for none; unknown types are None
```

The structures: `Volume`, `Application`, `Namespace`, `ReceiverStatus`, `MediaInformation`, `Metadata`, `Image`,
`Track`, `MediaStatus`, `ExtendedStatus`, `SeekableRange`, `DeviceInfo`. Times are seconds, levels 0 to 1.
`MediaInformation::custom_data` is the sender's own, given back by the receiver. Those that can hold an address show
nothing in `Debug`.

## Gotchas

- A device sends a `MEDIA_STATUS` that leaves out what did not change: the reader keeps what was said.
- A status answering another sender's request carries that sender's `requestId`; pick request ids apart from others'.
