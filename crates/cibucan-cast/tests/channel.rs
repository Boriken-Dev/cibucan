//! The channel against a scripted peer on loopback that speaks TLS, its frames from `vectors.txt`.

extern crate alloc;

use alloc::sync::Arc;
use core::net::SocketAddr;
use core::time::Duration;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Instant;

use cibucan_cast::channel::{Channel, Error, HEARTBEAT, PLATFORM};
use cibucan_cast::coqui_sslcontext::Tls;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

type Peer = rustls::StreamOwned<rustls::ServerConnection, TcpStream>;

/// A certificate made now: nothing of one is kept in a file.
// The `ring` provider is the one built here; its deprecation is about key exchange a loopback peer does not need.
#[allow(deprecated)]
fn server_config() -> Arc<rustls::ServerConfig> {
    let made =
        rcgen::generate_simple_self_signed(vec!["device.invalid".to_string()]).expect("made");
    let chain = vec![CertificateDer::from(made.cert)];
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(made.signing_key.serialize_der()));
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .expect("a server");
    Arc::new(config)
}

/// Accepts one connection and runs `script` over it.
fn peer(script: impl FnOnce(&mut Peer) + Send + 'static) -> (SocketAddr, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("loopback");
    let address = listener.local_addr().expect("an address");
    let config = server_config();
    let thread = thread::spawn(move || {
        let (tcp, _) = listener.accept().expect("accepted");
        tcp.set_read_timeout(Some(Duration::from_secs(10)))
            .expect("set");
        let session = rustls::ServerConnection::new(config).expect("a session");
        let mut stream = rustls::StreamOwned::new(session, tcp);
        while stream.conn.is_handshaking() {
            stream
                .conn
                .complete_io(&mut stream.sock)
                .expect("handshake");
        }
        script(&mut stream);
    });
    (address, thread)
}

/// The bytes of the block `name`.
fn vector(name: &str, sender: &str) -> Vec<u8> {
    let text = include_str!("vectors.txt");
    let block = text
        .split_once(&format!("\n[{name}]\n"))
        .unwrap_or_else(|| panic!("no vector {name}"))
        .1;
    let mut bytes = Vec::new();
    let mut length_at = None;
    for line in block.lines() {
        if line.starts_with('[') {
            break;
        }
        let mut rest = line.trim();
        while !rest.is_empty() && !rest.starts_with('#') {
            if let Some(quoted) = rest.strip_prefix('"') {
                let mut chars = quoted.char_indices();
                let end = loop {
                    match chars.next().expect("a closed string") {
                        (_, '\\') => {
                            let (_, escaped) = chars.next().expect("an escape");
                            bytes.push(escaped as u8);
                        }
                        (at, '"') => break at,
                        (_, plain) => bytes.push(plain as u8),
                    }
                };
                rest = quoted[end + 1..].trim_start();
                continue;
            }
            let (token, after) = rest.split_once(' ').unwrap_or((rest, ""));
            match token {
                "len" => {
                    length_at = Some(bytes.len());
                    bytes.extend([0; 4]);
                }
                "@sender" => {
                    bytes.push(u8::try_from(sender.len()).expect("short"));
                    bytes.extend(sender.bytes());
                }
                hex => bytes.push(u8::from_str_radix(hex, 16).expect("a byte in hex")),
            }
            rest = after.trim_start();
        }
    }
    if let Some(at) = length_at {
        let length = u32::try_from(bytes.len() - at - 4).expect("short");
        bytes[at..at + 4].copy_from_slice(&length.to_be_bytes());
    }
    bytes
}

fn tls() -> Tls {
    Tls::builder().build().expect("a configuration")
}

fn within(seconds: u64) -> Instant {
    Instant::now() + Duration::from_secs(seconds)
}

fn connect(address: SocketAddr) -> Channel {
    Channel::connect(&tls(), address, within(10)).expect("connected to a certificate nobody signed")
}

#[test]
fn what_is_sent_is_the_frame_written_down() {
    let (says, hears) = mpsc::channel();
    let (address, peer) = peer(move |stream| {
        let mut header = [0; 4];
        stream.read_exact(&mut header).expect("a length");
        let mut frame = header.to_vec();
        frame.resize(4 + u32::from_be_bytes(header) as usize, 0);
        stream.read_exact(&mut frame[4..]).expect("a message");
        says.send(frame).expect("heard");
    });
    let mut channel = connect(address);
    let ping = serde_json::json!({ "type": "PING" });
    channel
        .send(HEARTBEAT, PLATFORM, &ping, within(10))
        .expect("sent");
    let sent = hears.recv_timeout(Duration::from_secs(10)).expect("sent");
    assert_eq!(sent, vector("ping_sent", channel.sender()));
    peer.join().expect("the peer");
}

#[test]
fn a_message_arrives_whole_however_it_is_cut() {
    let (go, wait) = mpsc::channel::<()>();
    let (address, peer) = peer(move |stream| {
        let pong = vector("pong", "");
        let (first, rest) = pong.split_at(7);
        stream.write_all(first).expect("written");
        stream.flush().expect("flushed");
        wait.recv().expect("told");
        stream.write_all(rest).expect("written");
        stream.write_all(&vector("binary", "")).expect("written");
        stream.flush().expect("flushed");
        wait.recv().expect_err("the test ends first");
    });
    let mut channel = connect(address);
    let soon = Instant::now() + Duration::from_millis(100);
    assert_eq!(channel.receive(soon).expect_err("half"), Error::Timeout);
    go.send(()).expect("go");
    let packet = channel.receive(within(10)).expect("the rest");
    assert_eq!(packet.source, "receiver-0");
    assert_eq!(packet.destination, "*");
    assert_eq!(packet.namespace, HEARTBEAT);
    assert_eq!(packet.body.expect("text")["type"], "PONG");
    assert!(channel.receive(within(10)).expect("binary").body.is_none());
    drop(go);
    peer.join().expect("the peer");
}

#[test]
fn a_frame_that_cannot_be_right_is_refused() {
    let broken = [
        "over_limit",
        "huge",
        "empty",
        "cut_protobuf",
        "no_namespace",
        "unknown_version",
        "continued",
        "not_an_object",
        "not_json",
        "text_and_binary",
    ];
    for name in broken {
        let (done, wait) = mpsc::channel::<()>();
        let (address, peer) = peer(move |stream| {
            stream.write_all(&vector(name, "")).expect("written");
            stream.flush().expect("flushed");
            wait.recv().expect_err("the test ends first");
        });
        let mut channel = connect(address);
        let got = channel.receive(within(10));
        assert_eq!(got.err(), Some(Error::Message), "{name}");
        drop(done);
        peer.join().expect("the peer");
    }
}

#[test]
fn a_peer_that_leaves_ends_the_link_and_a_silent_one_times_out() {
    let (address, peer_left) = peer(|_| {});
    let mut channel = connect(address);
    peer_left.join().expect("the peer");
    assert_eq!(channel.receive(within(10)).err(), Some(Error::Link));

    let listener = TcpListener::bind("127.0.0.1:0").expect("loopback");
    let address = listener.local_addr().expect("an address");
    let soon = Instant::now() + Duration::from_millis(200);
    let silent = Channel::connect(&tls(), address, soon);
    assert_eq!(silent.err(), Some(Error::Timeout));
}
