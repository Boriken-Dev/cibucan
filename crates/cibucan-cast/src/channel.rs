//! The Cast v2 message channel. A protocol deadline covers every socket read and write.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;
use core::net::SocketAddr;
use prost::Message;
use rustls::pki_types::ServerName;
use serde_json::Value;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::time::Instant;

use coqui_sslcontext::Tls;
use coqui_transport::frame::{Codec, Decode, LengthDecoder, LengthPrefix};

/// The largest Cast message, excluding its four-byte header.
pub const MAX_MESSAGE: usize = 64 * 1024;
/// The connection namespace.
pub const CONNECTION: &str = "urn:x-cast:com.google.cast.tp.connection";
/// The heartbeat namespace.
pub const HEARTBEAT: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
/// The receiver control namespace.
pub const RECEIVER: &str = "urn:x-cast:com.google.cast.receiver";
/// The media control namespace.
pub const MEDIA: &str = "urn:x-cast:com.google.cast.media";
/// The device information namespace.
pub const DISCOVERY: &str = "urn:x-cast:com.google.cast.receiver.discovery";
/// The receiver platform's endpoint.
pub const PLATFORM: &str = "receiver-0";

const FRAME: LengthPrefix = LengthPrefix::u32_be().refuse_empty();

/// A channel failure. Text supplied by a peer never crosses this error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The operation ran past its deadline.
    Timeout,
    /// The socket closed or could not be opened.
    Link,
    /// TLS could not negotiate an encrypted channel.
    Tls,
    /// A message was malformed or too large.
    Message,
}

impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::Timeout => "the Cast receiver did not answer in time",
            Self::Link => "the Cast connection closed or could not be opened",
            Self::Tls => "the Cast TLS handshake failed",
            Self::Message => "the Cast message was malformed or too large",
        })
    }
}

impl core::error::Error for Error {}

fn io_error(error: &io::Error) -> Error {
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Error::Timeout,
        io::ErrorKind::InvalidData => Error::Message,
        _ => Error::Link,
    }
}

fn remaining(deadline: Instant) -> io::Result<core::time::Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
        .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))
}

struct Socket {
    tcp: TcpStream,
    deadline: Instant,
}

impl Read for Socket {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.tcp.set_read_timeout(Some(remaining(self.deadline)?))?;
        self.tcp.read(out)
    }
}

impl Write for Socket {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.tcp
            .set_write_timeout(Some(remaining(self.deadline)?))?;
        self.tcp.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

#[derive(Clone, PartialEq, Message)]
struct Wire {
    #[prost(uint32, optional, tag = "1")]
    version: Option<u32>,
    #[prost(string, optional, tag = "2")]
    source: Option<String>,
    #[prost(string, optional, tag = "3")]
    destination: Option<String>,
    #[prost(string, optional, tag = "4")]
    namespace: Option<String>,
    #[prost(uint32, optional, tag = "5")]
    payload_type: Option<u32>,
    #[prost(string, optional, tag = "6")]
    text: Option<String>,
    #[prost(bytes, optional, tag = "7")]
    binary: Option<Vec<u8>>,
    #[prost(bool, optional, tag = "8")]
    continued: Option<bool>,
}

/// A message received on one namespace. Its content may contain credentials.
pub struct Packet {
    /// The endpoint that sent the message.
    pub source: String,
    /// The intended endpoint or wildcard.
    pub destination: String,
    /// The message's namespace.
    pub namespace: String,
    /// The JSON object, or none for a binary message.
    pub body: Option<Value>,
}

impl fmt::Debug for Packet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Packet").finish_non_exhaustive()
    }
}

fn decoded(bytes: &[u8]) -> Result<Packet, Error> {
    let wire = Wire::decode(bytes).map_err(|_| Error::Message)?;
    if !matches!(wire.version, Some(0..=3)) || wire.continued == Some(true) {
        return Err(Error::Message);
    }
    let nonempty =
        |text: Option<String>| text.filter(|text| !text.is_empty()).ok_or(Error::Message);
    let body = match (wire.payload_type, wire.text, wire.binary) {
        (Some(0), Some(text), None) => {
            let body: Value = serde_json::from_str(&text).map_err(|_| Error::Message)?;
            if !body.is_object() {
                return Err(Error::Message);
            }
            Some(body)
        }
        (Some(1), None, Some(_)) => None,
        _ => return Err(Error::Message),
    };
    Ok(Packet {
        source: nonempty(wire.source)?,
        destination: nonempty(wire.destination)?,
        namespace: nonempty(wire.namespace)?,
        body,
    })
}

/// A blocking, point-to-point Cast channel.
pub struct Channel {
    tls: rustls::StreamOwned<rustls::ClientConnection, Socket>,
    decoder: LengthDecoder,
    sender: String,
}

impl fmt::Debug for Channel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Channel").finish_non_exhaustive()
    }
}

impl Channel {
    /// Opens the socket and verifies possession of the presented key. The certificate's identity is unproven.
    pub fn connect(tls: &Tls, address: SocketAddr, deadline: Instant) -> Result<Self, Error> {
        let tcp =
            TcpStream::connect_timeout(&address, remaining(deadline).map_err(|e| io_error(&e))?)
                .map_err(|e| io_error(&e))?;
        tcp.set_nodelay(true).map_err(|e| io_error(&e))?;
        let sender = format!(
            "sender-{}",
            tcp.local_addr().map_err(|e| io_error(&e))?.port()
        );
        let (config, shown) = tls.look().map_err(|_| Error::Tls)?;
        let mut connection =
            rustls::ClientConnection::new(config, ServerName::IpAddress(address.ip().into()))
                .map_err(|_| Error::Tls)?;
        let mut socket = Socket { tcp, deadline };
        while connection.is_handshaking() {
            connection
                .complete_io(&mut socket)
                .map_err(|e| match io_error(&e) {
                    Error::Message => Error::Tls,
                    other => other,
                })?;
        }
        shown.shown().ok_or(Error::Tls)?;
        Ok(Self {
            tls: rustls::StreamOwned::new(connection, socket),
            decoder: FRAME.decoder(MAX_MESSAGE),
            sender,
        })
    }

    /// The sender's endpoint for replies on this connection.
    pub fn sender(&self) -> &str {
        &self.sender
    }

    /// Sends one JSON object to the endpoint.
    pub fn send(
        &mut self,
        namespace: &str,
        destination: &str,
        body: &Value,
        deadline: Instant,
    ) -> Result<(), Error> {
        if !body.is_object() {
            return Err(Error::Message);
        }
        let wire = Wire {
            version: Some(0),
            source: Some(self.sender.clone()),
            destination: Some(destination.to_string()),
            namespace: Some(namespace.to_string()),
            payload_type: Some(0),
            text: Some(serde_json::to_string(body).map_err(|_| Error::Message)?),
            binary: None,
            continued: None,
        };
        if wire.encoded_len() > MAX_MESSAGE {
            return Err(Error::Message);
        }
        let frame = FRAME
            .encode(&wire.encode_to_vec(), MAX_MESSAGE)
            .map_err(|_| Error::Message)?;
        self.tls.sock.deadline = deadline;
        self.tls
            .write_all(&frame)
            .and_then(|()| self.tls.flush())
            .map_err(|e| io_error(&e))
    }

    /// Reads one complete message. A partial message is kept across a read timeout.
    pub fn receive(&mut self, deadline: Instant) -> Result<Packet, Error> {
        self.tls.sock.deadline = deadline;
        let mut bytes = [0; 8192];
        loop {
            remaining(deadline).map_err(|_| Error::Timeout)?;
            if let Some(message) = self.decoder.next_frame().map_err(|_| Error::Message)? {
                return decoded(&message);
            }
            match self.tls.read(&mut bytes) {
                Ok(0) => return Err(Error::Link),
                Ok(got) => self.decoder.push(&bytes[..got]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(io_error(&error)),
            }
        }
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        let _ = self.tls.sock.tcp.shutdown(Shutdown::Both);
    }
}
