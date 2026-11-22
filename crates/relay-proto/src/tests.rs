use super::client::{Client, Credentials, Event, MAX_DATA};
use super::*;

fn events(c: &mut Client) -> Vec<Event> {
    std::iter::from_fn(|| c.next_event()).collect()
}

fn sent(c: &mut Client) -> Vec<Vec<u8>> {
    std::iter::from_fn(|| c.take_message()).collect()
}

#[test]
fn packets_read_back_as_written() {
    let packets = [
        Packet::Connect {
            stream: 7,
            kind: StreamKind::Udp,
            port: 53,
            host: "1.1.1.1",
        },
        Packet::Data {
            stream: 7,
            data: b"\x00\x01payload",
        },
        Packet::Continue {
            stream: 0,
            buffer: 128,
        },
        Packet::Close {
            stream: 9,
            reason: reason::REFUSED,
        },
        Packet::Info {
            major: 2,
            minor: 1,
            extensions: vec![
                Extension {
                    id: extension::UDP,
                    data: vec![],
                },
                password_credentials("alice", "s3cret"),
            ],
        },
    ];
    for p in packets {
        assert_eq!(Packet::decode(&p.encode()).unwrap(), p);
    }
    // the layout of the spec: type, stream id little-endian, payload
    assert_eq!(
        Packet::Connect {
            stream: 1,
            kind: StreamKind::Tcp,
            port: 443,
            host: "a"
        }
        .encode(),
        [1, 1, 0, 0, 0, 1, 0xbb, 0x01, b'a']
    );
    assert_eq!(
        read_credentials(&password_credentials("alice", "s3cret").data),
        Some(("alice".into(), "s3cret".into()))
    );
    assert_eq!(
        Packet::decode(&[9, 0, 0, 0, 0]),
        Err(DecodeError::UnknownType(9))
    );
    assert_eq!(
        Packet::decode(&[3, 0, 0, 0, 0, 1]),
        Err(DecodeError::TooShort)
    );
}

/// A v1 server: CONTINUE on stream 0 at once. A stream opened before it waits, then gets the initial credit.
#[test]
fn a_v1_server_and_credit() {
    let mut c = Client::new(None);
    let s = c.connect(StreamKind::Tcp, "example.org", 80);
    c.send(s, &vec![7u8; MAX_DATA * 3]);
    assert!(sent(&mut c).is_empty(), "nothing before the handshake");
    c.receive(
        &Packet::Continue {
            stream: 0,
            buffer: 2,
        }
        .encode(),
    )
    .unwrap();
    assert_eq!(events(&mut c), [Event::Ready { version: 1 }]);
    let out = sent(&mut c);
    assert_eq!(out.len(), 3, "CONNECT and two DATA (the credit)");
    assert!(matches!(
        Packet::decode(&out[0]).unwrap(),
        Packet::Connect { port: 80, .. }
    ));
    assert_eq!(c.waiting(s), MAX_DATA);
    // more credit: the rest goes
    c.receive(
        &Packet::Continue {
            stream: s,
            buffer: 2,
        }
        .encode(),
    )
    .unwrap();
    assert_eq!(sent(&mut c).len(), 1);
    assert_eq!(c.waiting(s), 0);
    // data and the end from the server
    c.receive(
        &Packet::Data {
            stream: s,
            data: b"HTTP/1.1 200",
        }
        .encode(),
    )
    .unwrap();
    c.receive(
        &Packet::Close {
            stream: s,
            reason: reason::VOLUNTARY,
        }
        .encode(),
    )
    .unwrap();
    assert_eq!(
        events(&mut c),
        [
            Event::Data {
                stream: s,
                data: b"HTTP/1.1 200".to_vec()
            },
            Event::Closed {
                stream: s,
                reason: reason::VOLUNTARY
            }
        ]
    );
}

/// A v2 server that requires a password: the client answers INFO with its credentials, then waits for CONTINUE.
#[test]
fn a_v2_server_with_a_password() {
    let server_info = Packet::Info {
        major: 2,
        minor: 1,
        extensions: vec![
            Extension {
                id: extension::UDP,
                data: vec![],
            },
            Extension {
                id: extension::PASSWORD,
                data: vec![1],
            },
            Extension {
                id: extension::OPEN_CONFIRMATION,
                data: vec![],
            },
            Extension {
                id: extension::MOTD,
                data: b"hello".to_vec(),
            },
        ],
    }
    .encode();
    let mut c = Client::new(Some(Credentials {
        user: "alice".into(),
        password: "pw".into(),
    }));
    c.receive(&server_info).unwrap();
    let out = sent(&mut c);
    let Packet::Info {
        major: 2,
        extensions,
        ..
    } = Packet::decode(&out[0]).unwrap()
    else {
        panic!()
    };
    let creds = extensions
        .iter()
        .find(|e| e.id == extension::PASSWORD)
        .unwrap();
    assert_eq!(
        read_credentials(&creds.data),
        Some(("alice".into(), "pw".into()))
    );
    assert_eq!(c.motd(), Some("hello"));
    assert!(!c.is_ready());
    c.receive(
        &Packet::Continue {
            stream: 0,
            buffer: 64,
        }
        .encode(),
    )
    .unwrap();
    assert_eq!(events(&mut c), [Event::Ready { version: 2 }]);
    // with open confirmation, the stream's first CONTINUE says it is open
    let s = c.connect(StreamKind::Tcp, "example.org", 443);
    c.receive(
        &Packet::Continue {
            stream: s,
            buffer: 64,
        }
        .encode(),
    )
    .unwrap();
    assert_eq!(events(&mut c), [Event::Opened { stream: s }]);

    // without credentials the client gives up at once
    let mut c = Client::new(None);
    c.receive(&server_info).unwrap();
    assert_eq!(
        Packet::decode(&sent(&mut c)[0]).unwrap(),
        Packet::Close {
            stream: 0,
            reason: reason::AUTH_REQUIRED
        }
    );
    assert_eq!(
        events(&mut c),
        [Event::Refused {
            reason: reason::AUTH_REQUIRED
        }]
    );
    // a wrong password: the server closes stream 0
    let mut c = Client::new(Some(Credentials {
        user: "alice".into(),
        password: "no".into(),
    }));
    let waiting = c.connect(StreamKind::Udp, "1.1.1.1", 53);
    c.receive(&server_info).unwrap();
    c.receive(
        &Packet::Close {
            stream: 0,
            reason: reason::AUTH_INVALID,
        }
        .encode(),
    )
    .unwrap();
    assert_eq!(
        events(&mut c),
        [
            Event::Closed {
                stream: waiting,
                reason: reason::AUTH_INVALID
            },
            Event::Refused {
                reason: reason::AUTH_INVALID
            }
        ]
    );
    assert!(c.is_closed());
}

/// UDP takes no credit; a voluntary close waits for what is queued, another close does not.
#[test]
fn udp_and_closing() {
    let mut c = Client::new(None);
    c.receive(
        &Packet::Continue {
            stream: 0,
            buffer: 0,
        }
        .encode(),
    )
    .unwrap();
    let u = c.connect(StreamKind::Udp, "1.1.1.1", 53);
    c.send(u, b"query one");
    c.send(u, b"query two");
    assert_eq!(sent(&mut c).len(), 3, "CONNECT, two datagrams");
    let t = c.connect(StreamKind::Tcp, "example.org", 80);
    c.send(t, b"GET / HTTP/1.1\r\n\r\n");
    c.close(t, reason::VOLUNTARY);
    assert_eq!(
        sent(&mut c).len(),
        1,
        "CONNECT only: the data and the close wait for credit"
    );
    c.receive(
        &Packet::Continue {
            stream: t,
            buffer: 1,
        }
        .encode(),
    )
    .unwrap();
    let out = sent(&mut c);
    assert_eq!(out.len(), 2);
    assert_eq!(
        Packet::decode(&out[1]).unwrap(),
        Packet::Close {
            stream: t,
            reason: reason::VOLUNTARY
        }
    );
    c.close(u, reason::CLIENT_ERROR);
    assert_eq!(
        Packet::decode(&sent(&mut c)[0]).unwrap(),
        Packet::Close {
            stream: u,
            reason: reason::CLIENT_ERROR
        }
    );
}
