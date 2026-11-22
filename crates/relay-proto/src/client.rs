//! A Wisp client without I/O. The page opens the WebSocket (with a subprotocol, which asks for v2), hands every
//! message it receives to [`Client::receive`], sends what [`Client::take_message`] gives, and acts on the events. Streams
//! may be opened before the handshake is done: they wait.
//!
//! The handshake (protocol.md, "Handshake Steps"): a v2 server first sends INFO; the client answers with its own INFO
//! (with the user name and password when it has them) and the server accepts with CONTINUE on stream 0 or refuses with
//! CLOSE on stream 0. A v1 server sends CONTINUE on stream 0 at once. CONTINUE on stream 0 gives every stream's initial
//! credit: TCP DATA packets the client may send before the server's next CONTINUE for that stream.

use std::collections::{BTreeMap, VecDeque};

use crate::{Extension, Packet, StreamKind, extension, password_credentials, reason};

/// The largest payload sent in one DATA packet (credit counts packets, so they are made large).
pub const MAX_DATA: usize = 16 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Credentials {
    pub user: String,
    pub password: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The handshake is done (protocol version 1 or 2); waiting streams were opened.
    Ready {
        version: u8,
    },
    /// The relay refused the connection, or closed it (stream 0): every stream is gone.
    Refused {
        reason: u8,
    },
    /// The relay confirmed the stream's connection (the open-confirmation extension, v2).
    Opened {
        stream: u32,
    },
    Data {
        stream: u32,
        data: Vec<u8>,
    },
    /// The stream is closed (by the relay; `reason::VOLUNTARY` is the remote side's end of data).
    Closed {
        stream: u32,
        reason: u8,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// waiting for the server's first packet
    Start,
    /// v2: our INFO sent, waiting for CONTINUE or CLOSE on stream 0
    Accepting,
    Ready,
    Closed,
}

struct Stream {
    kind: StreamKind,
    host: String,
    port: u16,
    /// CONNECT sent
    connected: bool,
    /// TCP DATA packets that may be sent now
    credit: u32,
    /// payloads waiting for credit (or for the handshake)
    queue: VecDeque<Vec<u8>>,
    queued: usize,
    /// CLOSE to send once the queue is empty
    closing: Option<u8>,
    confirmed: bool,
}

pub struct Client {
    phase: Phase,
    version: u8,
    credentials: Option<Credentials>,
    initial: u32,
    /// both sides support the open-confirmation extension
    confirm: bool,
    motd: Option<String>,
    next: u32,
    streams: BTreeMap<u32, Stream>,
    out: VecDeque<Vec<u8>>,
    events: VecDeque<Event>,
}

/// What the client tells a v2 server it supports.
fn own_extensions(credentials: Option<&Credentials>, server: &[Extension]) -> Vec<Extension> {
    let mut e = vec![
        Extension {
            id: extension::UDP,
            data: Vec::new(),
        },
        Extension {
            id: extension::OPEN_CONFIRMATION,
            data: Vec::new(),
        },
    ];
    if let Some(c) = credentials
        && server.iter().any(|x| x.id == extension::PASSWORD)
    {
        e.push(password_credentials(&c.user, &c.password));
    }
    e
}

impl Client {
    pub fn new(credentials: Option<Credentials>) -> Client {
        Client {
            phase: Phase::Start,
            version: 0,
            credentials,
            initial: 0,
            confirm: false,
            motd: None,
            next: 1,
            streams: BTreeMap::new(),
            out: VecDeque::new(),
            events: VecDeque::new(),
        }
    }

    pub fn is_ready(&self) -> bool {
        self.phase == Phase::Ready
    }

    pub fn is_closed(&self) -> bool {
        self.phase == Phase::Closed
    }

    /// The server's message of the day (v2), if it sent one.
    pub fn motd(&self) -> Option<&str> {
        self.motd.as_deref()
    }

    /// The next message to send on the WebSocket.
    pub fn take_message(&mut self) -> Option<Vec<u8>> {
        self.out.pop_front()
    }

    pub fn next_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    /// A message from the WebSocket. An error: the relay does not speak Wisp (the connection is closed).
    pub fn receive(&mut self, message: &[u8]) -> Result<(), crate::DecodeError> {
        let packet = match Packet::decode(message) {
            Ok(p) => p,
            Err(e) => {
                self.fail(reason::CLIENT_ERROR);
                return Err(e);
            }
        };
        match (self.phase, packet) {
            (Phase::Start, Packet::Continue { stream: 0, buffer }) => self.ready(1, buffer),
            (Phase::Start, Packet::Info { extensions, .. }) => {
                let required = extensions.iter().any(|e| {
                    e.id == extension::PASSWORD && e.data.first().copied().unwrap_or(0) != 0
                });
                if required && self.credentials.is_none() {
                    self.out.push_back(
                        Packet::Close {
                            stream: 0,
                            reason: reason::AUTH_REQUIRED,
                        }
                        .encode(),
                    );
                    self.fail(reason::AUTH_REQUIRED);
                    return Ok(());
                }
                self.confirm = extensions
                    .iter()
                    .any(|e| e.id == extension::OPEN_CONFIRMATION);
                self.motd = extensions
                    .iter()
                    .find(|e| e.id == extension::MOTD)
                    .map(|e| String::from_utf8_lossy(&e.data).into_owned());
                let mine = own_extensions(self.credentials.as_ref(), &extensions);
                self.out.push_back(
                    Packet::Info {
                        major: 2,
                        minor: 1,
                        extensions: mine,
                    }
                    .encode(),
                );
                self.phase = Phase::Accepting;
            }
            (Phase::Accepting, Packet::Continue { stream: 0, buffer }) => self.ready(2, buffer),
            (Phase::Start | Phase::Accepting, Packet::Close { stream: 0, reason }) => {
                self.fail(reason)
            }
            (Phase::Ready, Packet::Close { stream: 0, reason }) => self.fail(reason),
            (Phase::Ready, Packet::Data { stream, data }) => {
                if self.streams.contains_key(&stream) {
                    self.events.push_back(Event::Data {
                        stream,
                        data: data.to_vec(),
                    });
                }
            }
            (Phase::Ready, Packet::Continue { stream, buffer }) => {
                if let Some(s) = self.streams.get_mut(&stream) {
                    s.credit = buffer;
                    if self.confirm && !s.confirmed {
                        s.confirmed = true;
                        self.events.push_back(Event::Opened { stream });
                    }
                    self.flush(stream);
                }
            }
            (Phase::Ready, Packet::Close { stream, reason })
                if self.streams.remove(&stream).is_some() =>
            {
                self.events.push_back(Event::Closed { stream, reason });
            }
            // anything else is out of place (a server never sends CONNECT); ignored
            _ => {}
        }
        Ok(())
    }

    /// The WebSocket closed: every stream is gone.
    pub fn disconnected(&mut self) {
        if self.phase != Phase::Closed {
            self.fail(reason::NETWORK_ERROR);
        }
    }

    fn ready(&mut self, version: u8, buffer: u32) {
        self.phase = Phase::Ready;
        self.version = version;
        self.initial = buffer;
        self.events.push_back(Event::Ready { version });
        let waiting: Vec<u32> = self.streams.keys().copied().collect();
        for id in waiting {
            if let Some(s) = self.streams.get_mut(&id) {
                s.credit = buffer;
            }
            self.flush(id);
        }
    }

    fn fail(&mut self, why: u8) {
        self.phase = Phase::Closed;
        for (stream, _) in std::mem::take(&mut self.streams) {
            self.events.push_back(Event::Closed {
                stream,
                reason: why,
            });
        }
        self.events.push_back(Event::Refused { reason: why });
    }

    /// Open a stream to `host`:`port` (a name or an address; the relay resolves names). Data may be sent at once; it
    /// waits for the handshake and for credit.
    pub fn connect(&mut self, kind: StreamKind, host: &str, port: u16) -> u32 {
        while self.next == 0 || self.streams.contains_key(&self.next) {
            self.next = self.next.wrapping_add(1);
        }
        let id = self.next;
        self.next = self.next.wrapping_add(1);
        self.streams.insert(
            id,
            Stream {
                kind,
                host: host.to_owned(),
                port,
                connected: false,
                credit: if self.phase == Phase::Ready {
                    self.initial
                } else {
                    0
                },
                queue: VecDeque::new(),
                queued: 0,
                closing: None,
                confirmed: false,
            },
        );
        if self.phase == Phase::Closed {
            self.streams.remove(&id);
            self.events.push_back(Event::Closed {
                stream: id,
                reason: reason::NETWORK_ERROR,
            });
        } else {
            self.flush(id);
        }
        id
    }

    /// Data for the stream's destination. A UDP stream's call is one datagram.
    pub fn send(&mut self, stream: u32, data: &[u8]) {
        let Some(s) = self.streams.get_mut(&stream) else {
            return;
        };
        if s.closing.is_some() {
            return;
        }
        match s.kind {
            StreamKind::Tcp => {
                for chunk in data.chunks(MAX_DATA) {
                    s.queue.push_back(chunk.to_vec());
                }
            }
            StreamKind::Udp => s.queue.push_back(data.to_vec()),
        }
        s.queued += data.len();
        self.flush(stream);
    }

    /// Bytes given to `send` and not sent yet (waiting for credit): a caller that produces data slows down on this.
    pub fn waiting(&self, stream: u32) -> usize {
        self.streams.get(&stream).map_or(0, |s| s.queued)
    }

    /// Close the stream: after what is waiting for it is sent, if `reason` is `VOLUNTARY`; at once otherwise.
    pub fn close(&mut self, stream: u32, why: u8) {
        let Some(s) = self.streams.get_mut(&stream) else {
            return;
        };
        if why != reason::VOLUNTARY {
            s.queue.clear();
            s.queued = 0;
        }
        s.closing = Some(why);
        self.flush(stream);
    }

    /// Send what the stream may send now.
    fn flush(&mut self, id: u32) {
        if self.phase != Phase::Ready {
            return;
        }
        let Some(s) = self.streams.get_mut(&id) else {
            return;
        };
        if !s.connected {
            s.connected = true;
            self.out.push_back(
                Packet::Connect {
                    stream: id,
                    kind: s.kind,
                    port: s.port,
                    host: &s.host,
                }
                .encode(),
            );
        }
        while let Some(front) = s.queue.front() {
            if s.kind == StreamKind::Tcp {
                if s.credit == 0 {
                    break;
                }
                s.credit -= 1;
            }
            self.out.push_back(
                Packet::Data {
                    stream: id,
                    data: front,
                }
                .encode(),
            );
            s.queued -= front.len();
            s.queue.pop_front();
        }
        if s.queue.is_empty()
            && let Some(why) = s.closing
        {
            self.out.push_back(
                Packet::Close {
                    stream: id,
                    reason: why,
                }
                .encode(),
            );
            self.streams.remove(&id);
        }
    }
}
