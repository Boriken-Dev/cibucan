//! Where a device is, as somebody typed it or as it was heard.

use alloc::format;
use alloc::string::{String, ToString};
use core::fmt;
use core::net::{IpAddr, SocketAddr};
use core::str::FromStr;
use std::net::ToSocketAddrs;
use std::sync::mpsc;
use std::time::Instant;

use cibucan::error;
use cibucan::guatiao::library::ProviderError;

const PORT: u16 = 8009;

#[derive(Clone, PartialEq, Eq, Hash)]
enum Endpoint {
    Socket(SocketAddr),
    Name(String, u16),
}

/// A host and a port, 8009 where none is given. Nothing else is accepted: no scheme, path or user.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Address(Endpoint);

impl Address {
    /// The socket addresses to try. A name is looked up on a thread of its own, which the system's resolver ends.
    pub(crate) fn resolve(
        &self,
        deadline: Instant,
    ) -> Result<alloc::vec::Vec<SocketAddr>, ProviderError> {
        let (host, port) = match &self.0 {
            Endpoint::Socket(socket) => return Ok(alloc::vec![*socket]),
            Endpoint::Name(host, port) => (host.clone(), *port),
        };
        let (send, receive) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let found = (host.as_str(), port)
                .to_socket_addrs()
                .map(|found| found.take(4).collect());
            let _ = send.send(found);
        });
        let left = deadline.saturating_duration_since(Instant::now());
        match receive.recv_timeout(left) {
            Ok(Ok(found)) => Ok(found),
            _ => Err(error::not_found("the device's name could not be looked up")),
        }
    }
}

impl From<SocketAddr> for Address {
    fn from(socket: SocketAddr) -> Self {
        Self(Endpoint::Socket(socket))
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Endpoint::Socket(socket) => socket.fmt(f),
            Endpoint::Name(host, port) => write!(f, "{host}:{port}"),
        }
    }
}

impl fmt::Debug for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Address").field(&self.to_string()).finish()
    }
}

impl FromStr for Address {
    type Err = ProviderError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let invalid = || error::bad_value("expected a host and an optional nonzero port");
        if let Ok(address) = value.parse::<IpAddr>() {
            return Ok(SocketAddr::new(address, PORT).into());
        }
        if let Ok(socket) = value.parse::<SocketAddr>() {
            return (socket.port() != 0)
                .then(|| socket.into())
                .ok_or_else(invalid);
        }
        if let Some(host) = value
            .strip_prefix('[')
            .and_then(|text| text.strip_suffix(']'))
        {
            return format!("[{host}]:{PORT}")
                .parse::<SocketAddr>()
                .map(Into::into)
                .map_err(|_| invalid());
        }
        let (host, port) = match value.split_once(':') {
            Some((_, port)) if !port.bytes().all(|byte| byte.is_ascii_digit()) => {
                return Err(invalid());
            }
            Some((host, port)) => {
                let port = port.parse::<u16>().ok().filter(|port| *port > 0);
                (host, port.ok_or_else(invalid)?)
            }
            None => (value, PORT),
        };
        let valid_label = |part: &str| {
            !part.is_empty()
                && part.len() <= 63
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        };
        let labels = host.strip_suffix('.').unwrap_or(host);
        if host.len() > 253 || !labels.split('.').all(valid_label) {
            return Err(invalid());
        }
        Ok(Self(Endpoint::Name(host.to_ascii_lowercase(), port)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_and_an_optional_port_and_nothing_else() {
        let shown = |text: &str| text.parse::<Address>().expect(text).to_string();
        assert_eq!(shown("10.1.2.3"), "10.1.2.3:8009");
        assert_eq!(shown("192.168.9.4:9000"), "192.168.9.4:9000");
        assert_eq!(shown("2001:db8::1"), "[2001:db8::1]:8009");
        assert_eq!(shown("[2001:db8::1]"), "[2001:db8::1]:8009");
        assert_eq!(shown("Speaker.example:81"), "speaker.example:81");
        for wrong in [
            "",
            "10.1.2.3:0",
            "host:",
            "host:99999",
            "http://host",
            "host/path",
            "user@host",
            "a b",
            "-host",
        ] {
            assert!(wrong.parse::<Address>().is_err(), "{wrong}");
        }
    }
}
