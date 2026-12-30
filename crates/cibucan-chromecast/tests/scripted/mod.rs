//! A Cast device on loopback, written from the protocol: TLS with a certificate made now, a four-byte length before
//! each protobuf envelope, and the JSON of `vectors.txt`. It shares no code with the sender it tests.

extern crate alloc;

use alloc::sync::Arc;
use core::net::SocketAddr;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::mpsc;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Instant;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{Value, json};

pub const RECEIVER: &str = "urn:x-cast:com.google.cast.receiver";
pub const MEDIA: &str = "urn:x-cast:com.google.cast.media";
const HEARTBEAT: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
const DISCOVERY: &str = "urn:x-cast:com.google.cast.receiver.discovery";

fn vector(name: &str, fill: &[(&str, String)]) -> String {
    let text = include_str!("vectors.txt");
    let block = text
        .split_once(&format!("\n[{name}]\n"))
        .unwrap_or_else(|| panic!("no vector {name}"))
        .1;
    let mut block = block.split("\n\n").next().unwrap_or_default().to_string();
    for (key, value) in fill {
        block = block.replace(&format!("${key}"), value);
    }
    let value: Value = serde_json::from_str(&block).unwrap_or_else(|e| panic!("{name}: {e}"));
    value.to_string()
}

// The envelope, by the field numbers of the protocol's `CastMessage`.

fn varint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn text_field(field: u64, text: &str, out: &mut Vec<u8>) {
    varint(field << 3 | 2, out);
    varint(text.len() as u64, out);
    out.extend(text.bytes());
}

fn frame(source: &str, destination: &str, namespace: &str, payload: &str) -> Vec<u8> {
    let mut message = vec![0x08, 0x00];
    text_field(2, source, &mut message);
    text_field(3, destination, &mut message);
    text_field(4, namespace, &mut message);
    message.extend([0x28, 0x00]);
    text_field(6, payload, &mut message);
    let mut framed = u32::try_from(message.len())
        .expect("short")
        .to_be_bytes()
        .to_vec();
    framed.extend(message);
    framed
}

#[derive(Debug, Default)]
struct Envelope {
    source: String,
    destination: String,
    namespace: String,
    payload: String,
}

fn number(bytes: &mut &[u8]) -> u64 {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = bytes.split_first().expect("a varint");
        *bytes = rest;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            break;
        }
    }
    value
}

fn envelope(mut bytes: &[u8]) -> Envelope {
    let mut read = Envelope::default();
    while !bytes.is_empty() {
        let key = number(&mut bytes);
        if key & 7 == 0 {
            number(&mut bytes);
            continue;
        }
        assert_eq!(key & 7, 2, "a length-delimited field");
        let length = usize::try_from(number(&mut bytes)).expect("short");
        let (field, rest) = bytes.split_at(length);
        bytes = rest;
        let text = String::from_utf8(field.to_vec()).expect("text");
        match key >> 3 {
            2 => read.source = text,
            3 => read.destination = text,
            4 => read.namespace = text,
            6 => read.payload = text,
            _ => {}
        }
    }
    read
}

/// What a test makes the connection do.
enum Order {
    Write(Vec<u8>),
    Close,
}

struct Device {
    level: f64,
    muted: bool,
    app: bool,
    /// The media of the load that plays, its state, time and tracks.
    media: Option<Value>,
    player: &'static str,
    time: f64,
    active: Value,
    /// Every request received, but pings, with the namespace it came on.
    heard: Vec<(String, Value)>,
    links: Vec<(usize, mpsc::Sender<Order>)>,
    connections: usize,
    /// The number of the media session, a new one for each load.
    session: u64,
    /// Who the device says it is.
    id: &'static str,
    /// Loads wait here until answered, each with its requestId.
    hold: bool,
    held: Option<u64>,
    begins_anyway: bool,
    forgets_custom_data: bool,
}

const ITSELF: &str = "0123456789ABCDEF0123456789ABCDEF";

struct Shared {
    device: Mutex<Device>,
    silent: AtomicBool,
    closed: AtomicBool,
    refuse: Mutex<Option<String>>,
    no_launch: AtomicBool,
    live_range: Mutex<Option<(f64, f64, bool)>>,
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The scripted device.
pub struct Scripted {
    pub address: SocketAddr,
    shared: Arc<Shared>,
}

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

impl Scripted {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("loopback");
        let address = listener.local_addr().expect("an address");
        let shared = Arc::new(Shared {
            device: Mutex::new(Device {
                level: 0.5,
                muted: false,
                app: false,
                media: None,
                player: "PLAYING",
                time: 0.0,
                active: json!([]),
                heard: Vec::new(),
                links: Vec::new(),
                connections: 0,
                session: 0,
                id: ITSELF,
                hold: false,
                held: None,
                begins_anyway: false,
                forgets_custom_data: false,
            }),
            silent: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            refuse: Mutex::new(None),
            no_launch: AtomicBool::new(false),
            live_range: Mutex::new(None),
        });
        let config = server_config();
        let serving = Arc::clone(&shared);
        thread::spawn(move || {
            for tcp in listener.incoming() {
                if serving.closed.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(tcp) = tcp else { continue };
                let (serving, config) = (Arc::clone(&serving), Arc::clone(&config));
                thread::spawn(move || serving.serve(tcp, config));
            }
        });
        Self { address, shared }
    }

    /// Refuses to load this media type.
    pub fn refuse(&self, content_type: &str) {
        *lock(&self.shared.refuse) = Some(content_type.into());
    }

    /// Refuses to start its media receiver.
    pub fn refuse_launch(&self) {
        self.shared.no_launch.store(true, Ordering::SeqCst);
    }

    /// Says nothing and takes nothing while silent, its connections left open.
    pub fn silent(&self, silent: bool) {
        self.shared.silent.store(silent, Ordering::SeqCst);
    }

    /// The part of a live item that can be gone to, in seconds, and whether its beginning moves.
    pub fn live_range(&self, start: f64, end: f64, moving: bool) {
        *lock(&self.shared.live_range) = Some((start, end, moving));
    }

    /// Another device answers at this address from now on, or with `false` this one again.
    pub fn replaced(&self, replaced: bool) {
        lock(&self.shared.device).id = if replaced {
            "FEDCBA9876543210FEDCBA9876543210"
        } else {
            ITSELF
        };
    }

    /// Takes loads and does not answer them.
    pub fn hold_loads(&self) {
        lock(&self.shared.device).hold = true;
    }

    /// Answers the load it holds.
    pub fn answer_load(&self) {
        let mut device = lock(&self.shared.device);
        let id = device.held.take().expect("a held load");
        let status = self.shared.media_status(&device, id);
        drop(device);
        self.broadcast("transport-1", MEDIA, &status);
    }

    /// Plays at once what it is asked to load paused.
    pub fn begins_anyway(&self) {
        lock(&self.shared.device).begins_anyway = true;
    }

    /// Gives nothing back of what a load attached to its item.
    pub fn forget_custom_data(&self) {
        lock(&self.shared.device).forgets_custom_data = true;
    }

    /// The types of everything received but pings, in order.
    pub fn received(&self) -> Vec<String> {
        let device = lock(&self.shared.device);
        let kind = |(_, body): &(String, Value)| body["type"].as_str().map(Into::into);
        device.heard.iter().filter_map(kind).collect()
    }

    /// Closes every connection.
    pub fn drop_links(&self) {
        for (_, link) in lock(&self.shared.device).links.drain(..) {
            let _ = link.send(Order::Close);
        }
    }

    /// Takes no more connections and closes those it has.
    pub fn vanish(&self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        // Wakes the listener so that it lets go of the port.
        let _ = TcpStream::connect(self.address);
        self.drop_links();
    }

    /// Sends bytes as they are, to every connection.
    pub fn send_raw(&self, bytes: &[u8]) {
        for (_, link) in &lock(&self.shared.device).links {
            let _ = link.send(Order::Write(bytes.to_vec()));
        }
    }

    fn broadcast(&self, source: &str, namespace: &str, payload: &str) {
        self.send_raw(&frame(source, "*", namespace, payload));
    }

    /// Somebody else pauses or resumes, at this time.
    pub fn another_sets(&self, player: &'static str, time: f64) {
        let mut device = lock(&self.shared.device);
        device.player = player;
        device.time = time;
        let status = self.shared.media_status(&device, 0);
        drop(device);
        self.broadcast("transport-1", MEDIA, &status);
    }

    /// Somebody else turns the volume.
    pub fn another_turns(&self, level: f64) {
        let mut device = lock(&self.shared.device);
        device.level = level;
        let status = Shared::receiver_status(&device, 0);
        drop(device);
        self.broadcast("receiver-0", RECEIVER, &status);
    }

    /// The item reaches its end.
    pub fn finish(&self) {
        let mut device = lock(&self.shared.device);
        device.player = "IDLE";
        let extra = r#","idleReason":"FINISHED""#;
        let status = self.shared.media_status_with(&device, 0, extra);
        drop(device);
        self.broadcast("transport-1", MEDIA, &status);
    }

    /// The requests of this type received so far.
    pub fn requests(&self, kind: &str) -> Vec<Value> {
        let device = lock(&self.shared.device);
        device
            .heard
            .iter()
            .filter(|(_, body)| body["type"] == kind)
            .map(|(_, body)| body.clone())
            .collect()
    }

    /// Waits until a request of this type was received `count` times.
    pub fn wait_for(&self, kind: &str, count: usize) -> Vec<Value> {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let requests = self.requests(kind);
            if requests.len() >= count {
                return requests;
            }
            assert!(Instant::now() < until, "no {kind} arrived");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Scripted {
    fn drop(&mut self) {
        self.vanish();
    }
}

impl Shared {
    fn receiver_status(device: &Device, id: u64) -> String {
        let name = if device.app {
            "receiver_app"
        } else {
            "receiver_idle"
        };
        vector(
            name,
            &[
                ("id", id.to_string()),
                ("level", device.level.to_string()),
                ("muted", device.muted.to_string()),
            ],
        )
    }

    fn media_status_with(&self, device: &Device, id: u64, extra: &str) -> String {
        let Some(media) = &device.media else {
            return vector("media_none", &[("id", id.to_string())]);
        };
        let live = *lock(&self.live_range);
        let range = live.map_or_else(String::new, |(start, end, moving)| {
            let range = json!({ "start": start, "end": end, "isMovingWindow": moving });
            format!(r#","liveSeekableRange":{range}"#)
        });
        vector(
            "media_status",
            &[
                ("id", id.to_string()),
                ("session", device.session.to_string()),
                ("player", device.player.into()),
                ("time", device.time.to_string()),
                ("active", device.active.to_string()),
                ("media", media.to_string()),
                ("extra", format!("{range}{extra}")),
            ],
        )
    }

    fn media_status(&self, device: &Device, id: u64) -> String {
        self.media_status_with(device, id, "")
    }

    /// The answer to one request, and the endpoint that gives it.
    fn answer(&self, namespace: &str, body: &Value) -> Option<String> {
        let id = body["requestId"].as_u64().unwrap_or(0);
        let kind = body["type"].as_str().unwrap_or_default();
        let mut device = lock(&self.device);
        if kind != "PING" {
            device.heard.push((namespace.into(), body.clone()));
        }
        let only_id = [("id", id.to_string())];
        let answer = match (namespace, kind) {
            (HEARTBEAT, "PING") => vector("pong", &[]),
            (DISCOVERY, "GET_DEVICE_INFO") => vector(
                "device_info",
                &[("id", id.to_string()), ("device", device.id.into())],
            ),
            (RECEIVER, "GET_STATUS") => Self::receiver_status(&device, id),
            (RECEIVER, "LAUNCH") if self.no_launch.load(Ordering::SeqCst) => {
                vector("launch_error", &only_id)
            }
            (RECEIVER, "LAUNCH") => {
                assert_eq!(body["appId"], "CC1AD845");
                device.app = true;
                Self::receiver_status(&device, id)
            }
            (RECEIVER, "SET_VOLUME") => {
                if let Some(level) = body["volume"]["level"].as_f64() {
                    device.level = level;
                }
                if let Some(muted) = body["volume"]["muted"].as_bool() {
                    device.muted = muted;
                }
                Self::receiver_status(&device, id)
            }
            (RECEIVER, "STOP") => {
                assert_eq!(body["sessionId"], "run-1");
                device.app = false;
                device.media = None;
                Self::receiver_status(&device, id)
            }
            (MEDIA, "GET_STATUS") => self.media_status(&device, id),
            (MEDIA, "LOAD") => {
                let refused = lock(&self.refuse);
                if refused.as_deref() == body["media"]["contentType"].as_str() {
                    vector("load_failed", &only_id)
                } else {
                    let mut media = body["media"].clone();
                    if device.forgets_custom_data {
                        media.as_object_mut().expect("media").remove("customData");
                    }
                    device.media = Some(media);
                    device.session += 1;
                    let stands = body["autoplay"] == false && !device.begins_anyway;
                    device.player = if stands { "PAUSED" } else { "PLAYING" };
                    device.time = body["currentTime"].as_f64().unwrap_or(0.0);
                    device.active = json!([]);
                    if device.hold {
                        device.held = Some(id);
                        return None;
                    }
                    self.media_status(&device, id)
                }
            }
            (MEDIA, "PLAY" | "PAUSE" | "SEEK" | "EDIT_TRACKS_INFO" | "STOP") => {
                assert_eq!(body["mediaSessionId"], device.session);
                match kind {
                    "PLAY" => device.player = "PLAYING",
                    "PAUSE" => device.player = "PAUSED",
                    "SEEK" => device.time = body["currentTime"].as_f64().expect("a time"),
                    "EDIT_TRACKS_INFO" => device.active = body["activeTrackIds"].clone(),
                    _ => {}
                }
                if kind == "STOP" {
                    let time = device.time.to_string();
                    device.media = None;
                    let session = device.session.to_string();
                    vector(
                        "media_stopped",
                        &[("id", id.to_string()), ("session", session), ("time", time)],
                    )
                } else {
                    self.media_status(&device, id)
                }
            }
            _ => return None,
        };
        Some(answer)
    }

    fn serve(&self, tcp: TcpStream, config: Arc<rustls::ServerConfig>) {
        let (orders, ordered) = mpsc::channel();
        let Ok(socket) = tcp.try_clone() else { return };
        let _ = tcp.set_read_timeout(Some(Duration::from_secs(10)));
        let Ok(session) = rustls::ServerConnection::new(config) else {
            return;
        };
        let mut stream = rustls::StreamOwned::new(session, tcp);
        while stream.conn.is_handshaking() {
            if stream.conn.complete_io(&mut stream.sock).is_err() {
                return;
            }
        }
        let _ = stream.sock.set_read_timeout(Some(Duration::from_millis(5)));
        let this = {
            let mut device = lock(&self.device);
            device.connections += 1;
            let this = device.connections;
            device.links.push((this, orders));
            this
        };
        let mut read = Vec::new();
        let mut bytes = [0; 4096];
        loop {
            while let Ok(order) = ordered.try_recv() {
                match order {
                    Order::Write(bytes) => {
                        if !self.silent.load(Ordering::SeqCst)
                            && (stream.write_all(&bytes).is_err() || stream.flush().is_err())
                        {
                            return;
                        }
                    }
                    Order::Close => {
                        let _ = socket.shutdown(Shutdown::Both);
                        return;
                    }
                }
            }
            match stream.read(&mut bytes) {
                Ok(0) => return,
                Ok(got) => read.extend_from_slice(&bytes[..got]),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => return,
            }
            while read.len() >= 4 {
                let length = u32::from_be_bytes([read[0], read[1], read[2], read[3]]) as usize;
                if read.len() < 4 + length {
                    break;
                }
                let message = envelope(&read[4..4 + length]);
                read.drain(..4 + length);
                if self.silent.load(Ordering::SeqCst) {
                    continue;
                }
                let body: Value = serde_json::from_str(&message.payload).expect("JSON");
                if let Some(answer) = self.answer(&message.namespace, &body) {
                    let framed = frame(
                        &message.destination,
                        &message.source,
                        &message.namespace,
                        &answer,
                    );
                    if stream.write_all(&framed).is_err() || stream.flush().is_err() {
                        return;
                    }
                    // A change is told to every sender, under the request that made it.
                    let asked = body["type"].as_str().unwrap_or_default();
                    if !matches!(asked, "PING" | "GET_STATUS" | "GET_DEVICE_INFO") {
                        let told = frame(&message.destination, "*", &message.namespace, &answer);
                        for (link, orders) in &lock(&self.device).links {
                            if *link != this {
                                let _ = orders.send(Order::Write(told.clone()));
                            }
                        }
                    }
                }
            }
        }
    }
}
