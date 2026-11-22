//! The Wisp protocol (`MercuryWorkshop/wisp-protocol`, `protocol.md` v1 and v2.1), written from the specification alone:
//! many TCP and UDP streams over one WebSocket, each message one packet. The packets are
//! here; the client (`client`) is a state machine without I/O, driven by the page (downloads, the guest's gateway);
//! the relay server (`tm-relay`) uses the packets.

pub mod client;

use std::fmt;

pub const CONNECT: u8 = 0x01;
pub const DATA: u8 = 0x02;
pub const CONTINUE: u8 = 0x03;
pub const CLOSE: u8 = 0x04;
pub const INFO: u8 = 0x05;

/// Close reasons.
pub mod reason {
    pub const UNKNOWN: u8 = 0x01;
    /// voluntary: the end of the stream
    pub const VOLUNTARY: u8 = 0x02;
    pub const NETWORK_ERROR: u8 = 0x03;
    pub const INCOMPATIBLE_EXTENSIONS: u8 = 0x04;
    pub const INVALID: u8 = 0x41;
    pub const UNREACHABLE: u8 = 0x42;
    pub const TIMED_OUT: u8 = 0x43;
    pub const REFUSED: u8 = 0x44;
    pub const DATA_TIMED_OUT: u8 = 0x47;
    pub const BLOCKED: u8 = 0x48;
    pub const THROTTLED: u8 = 0x49;
    pub const CLIENT_ERROR: u8 = 0x81;
    pub const AUTH_INVALID: u8 = 0xc0;
    pub const AUTH_SIGNATURE: u8 = 0xc1;
    pub const AUTH_REQUIRED: u8 = 0xc2;

    /// In words, for logs and the page (after "the relay: " or the like, so the relay is not named again).
    pub fn describe(r: u8) -> &'static str {
        match r {
            VOLUNTARY => "closed",
            NETWORK_ERROR => "a network error",
            INCOMPATIBLE_EXTENSIONS => "incompatible extensions",
            INVALID => "an invalid destination",
            UNREACHABLE => "the destination is unreachable",
            TIMED_OUT => "the destination did not answer",
            REFUSED => "the destination refused the connection",
            DATA_TIMED_OUT => "the transfer timed out",
            BLOCKED => "the destination is blocked",
            THROTTLED => "throttled",
            CLIENT_ERROR => "the client failed",
            AUTH_INVALID => "the user name or password is wrong",
            AUTH_SIGNATURE => "the key signature is wrong",
            AUTH_REQUIRED => "a user name and password are needed",
            _ => "unknown reason",
        }
    }
}

/// Extension ids (v2).
pub mod extension {
    pub const UDP: u8 = 0x01;
    pub const PASSWORD: u8 = 0x02;
    pub const KEY: u8 = 0x03;
    pub const MOTD: u8 = 0x04;
    pub const OPEN_CONFIRMATION: u8 = 0x05;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamKind {
    Tcp,
    Udp,
}

/// One extension's entry in an INFO packet: its id and its metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Extension {
    pub id: u8,
    pub data: Vec<u8>,
}

/// A packet. DATA borrows its payload from the message it was read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Packet<'a> {
    Connect {
        stream: u32,
        kind: StreamKind,
        port: u16,
        host: &'a str,
    },
    Data {
        stream: u32,
        data: &'a [u8],
    },
    Continue {
        stream: u32,
        buffer: u32,
    },
    Close {
        stream: u32,
        reason: u8,
    },
    Info {
        major: u8,
        minor: u8,
        extensions: Vec<Extension>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    TooShort,
    UnknownType(u8),
    BadStreamKind(u8),
    NotUtf8,
    BadExtensions,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::TooShort => write!(f, "a packet too short for its type"),
            DecodeError::UnknownType(t) => write!(f, "an unknown packet type {t:#x}"),
            DecodeError::BadStreamKind(k) => write!(f, "an unknown stream type {k:#x}"),
            DecodeError::NotUtf8 => write!(f, "a host name that is not UTF-8"),
            DecodeError::BadExtensions => write!(f, "malformed extensions"),
        }
    }
}

impl std::error::Error for DecodeError {}

fn header(kind: u8, stream: u32, payload: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload);
    out.push(kind);
    out.extend_from_slice(&stream.to_le_bytes());
    out
}

impl Packet<'_> {
    pub fn stream(&self) -> u32 {
        match self {
            Packet::Connect { stream, .. }
            | Packet::Data { stream, .. }
            | Packet::Continue { stream, .. }
            | Packet::Close { stream, .. } => *stream,
            Packet::Info { .. } => 0,
        }
    }

    /// The packet as one WebSocket message (little-endian, strings not terminated).
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Packet::Connect {
                stream,
                kind,
                port,
                host,
            } => {
                let mut out = header(CONNECT, *stream, 3 + host.len());
                out.push(match kind {
                    StreamKind::Tcp => 0x01,
                    StreamKind::Udp => 0x02,
                });
                out.extend_from_slice(&port.to_le_bytes());
                out.extend_from_slice(host.as_bytes());
                out
            }
            Packet::Data { stream, data } => {
                let mut out = header(DATA, *stream, data.len());
                out.extend_from_slice(data);
                out
            }
            Packet::Continue { stream, buffer } => {
                let mut out = header(CONTINUE, *stream, 4);
                out.extend_from_slice(&buffer.to_le_bytes());
                out
            }
            Packet::Close { stream, reason } => {
                let mut out = header(CLOSE, *stream, 1);
                out.push(*reason);
                out
            }
            Packet::Info {
                major,
                minor,
                extensions,
            } => {
                let mut out = header(INFO, 0, 2);
                out.push(*major);
                out.push(*minor);
                for e in extensions {
                    out.push(e.id);
                    out.extend_from_slice(&(e.data.len() as u32).to_le_bytes());
                    out.extend_from_slice(&e.data);
                }
                out
            }
        }
    }

    pub fn decode(message: &[u8]) -> Result<Packet<'_>, DecodeError> {
        if message.len() < 5 {
            return Err(DecodeError::TooShort);
        }
        let stream = u32::from_le_bytes(message[1..5].try_into().unwrap());
        let p = &message[5..];
        Ok(match message[0] {
            CONNECT => {
                if p.len() < 3 {
                    return Err(DecodeError::TooShort);
                }
                let kind = match p[0] {
                    0x01 => StreamKind::Tcp,
                    0x02 => StreamKind::Udp,
                    k => return Err(DecodeError::BadStreamKind(k)),
                };
                let port = u16::from_le_bytes([p[1], p[2]]);
                let host = std::str::from_utf8(&p[3..]).map_err(|_| DecodeError::NotUtf8)?;
                Packet::Connect {
                    stream,
                    kind,
                    port,
                    host,
                }
            }
            DATA => Packet::Data { stream, data: p },
            CONTINUE => {
                let b: [u8; 4] = p.get(..4).ok_or(DecodeError::TooShort)?.try_into().unwrap();
                Packet::Continue {
                    stream,
                    buffer: u32::from_le_bytes(b),
                }
            }
            CLOSE => Packet::Close {
                stream,
                reason: *p.first().ok_or(DecodeError::TooShort)?,
            },
            INFO => {
                if p.len() < 2 {
                    return Err(DecodeError::TooShort);
                }
                let mut extensions = Vec::new();
                let mut rest = &p[2..];
                while !rest.is_empty() {
                    if rest.len() < 5 {
                        return Err(DecodeError::BadExtensions);
                    }
                    let len = u32::from_le_bytes(rest[1..5].try_into().unwrap()) as usize;
                    let data = rest.get(5..5 + len).ok_or(DecodeError::BadExtensions)?;
                    extensions.push(Extension {
                        id: rest[0],
                        data: data.to_vec(),
                    });
                    rest = &rest[5 + len..];
                }
                Packet::Info {
                    major: p[0],
                    minor: p[1],
                    extensions,
                }
            }
            t => return Err(DecodeError::UnknownType(t)),
        })
    }
}

/// The password extension's client metadata: the user name's length, the name, then the password.
pub fn password_credentials(user: &str, password: &str) -> Extension {
    let mut data = vec![user.len().min(255) as u8];
    data.extend_from_slice(&user.as_bytes()[..user.len().min(255)]);
    data.extend_from_slice(password.as_bytes());
    Extension {
        id: extension::PASSWORD,
        data,
    }
}

/// The user name and password from the password extension's client metadata.
pub fn read_credentials(data: &[u8]) -> Option<(String, String)> {
    let n = *data.first()? as usize;
    let user = std::str::from_utf8(data.get(1..1 + n)?).ok()?;
    let password = std::str::from_utf8(data.get(1 + n..)?).ok()?;
    Some((user.to_owned(), password.to_owned()))
}

#[cfg(test)]
mod tests;
