//! The relay against the client of `tm-relay-proto`, over real WebSockets and sockets on this machine.

use super::*;
use tm_relay_proto::client::{Client, Credentials, Event};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

type Ws = tokio_tungstenite::WebSocketStream<TcpStream>;

async fn relay(credentials: Option<(&str, &str)>) -> SocketAddr {
    relay_with(
        credentials,
        Some(vec!["http://localhost:5173".into()]),
        false,
    )
    .await
}

async fn relay_with(
    credentials: Option<(&str, &str)>,
    origins: Option<Vec<String>>,
    block_private: bool,
) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let config = Arc::new(Config {
        origins,
        block_private,
        credentials: credentials.map(|(u, p)| (u.to_owned(), p.to_owned())),
        buffer: 4,
        verbose: false,
    });
    tokio::spawn(serve(listener, None, config));
    address
}

/// A TCP server that sends back what it gets.
async fn tcp_echo() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                while let Ok(n) = s.read(&mut buf).await {
                    if n == 0 || s.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    address
}

async fn udp_echo() -> SocketAddr {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    tokio::spawn(async move {
        let mut buf = vec![0u8; 65536];
        while let Ok((n, from)) = socket.recv_from(&mut buf).await {
            let _ = socket.send_to(&buf[..n], from).await;
        }
    });
    address
}

async fn open(relay: SocketAddr, origin: &str, v2: bool) -> Result<Ws, String> {
    let mut request = format!("ws://{relay}/").into_client_request().unwrap();
    request
        .headers_mut()
        .insert("origin", origin.parse().unwrap());
    if v2 {
        request
            .headers_mut()
            .insert("sec-websocket-protocol", "wisp-v2".parse().unwrap());
    }
    let tcp = TcpStream::connect(relay).await.unwrap();
    tokio_tungstenite::client_async(request, tcp)
        .await
        .map(|(ws, _)| ws)
        .map_err(|e| e.to_string())
}

/// Carry messages both ways, handing each event to `seen`, until it returns true.
async fn run(ws: &mut Ws, client: &mut Client, mut seen: impl FnMut(Event) -> bool) {
    loop {
        while let Some(m) = client.take_message() {
            ws.send(Message::Binary(m.into())).await.unwrap();
        }
        while let Some(e) = client.next_event() {
            if seen(e) {
                return;
            }
        }
        match timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("the relay answers")
        {
            Some(Ok(Message::Binary(b))) => client.receive(&b).unwrap(),
            Some(Ok(_)) => {}
            _ => client.disconnected(),
        }
    }
}

#[tokio::test]
async fn a_v1_client_reaches_a_tcp_server() {
    let (relay, echo) = (relay(None).await, tcp_echo().await);
    let mut ws = open(relay, "http://localhost:5173", false).await.unwrap();
    let mut c = Client::new(None);
    run(&mut ws, &mut c, |e| e == Event::Ready { version: 1 }).await;
    let s = c.connect(StreamKind::Tcp, "127.0.0.1", echo.port());
    // far more than the credit of 4 packets: the relay's CONTINUEs let the rest through
    let sent: Vec<u8> = (0..300_000u32).map(|k| (k % 251) as u8).collect();
    c.send(s, &sent);
    let mut got = Vec::new();
    run(&mut ws, &mut c, |e| {
        if let Event::Data { data, .. } = e {
            got.extend(data);
        }
        got.len() >= sent.len()
    })
    .await;
    assert_eq!(got, sent);
    // a port nobody listens on: the relay says it was refused
    let closed = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let r = c.connect(StreamKind::Tcp, "127.0.0.1", closed.port());
    let mut why = None;
    run(&mut ws, &mut c, |e| match e {
        Event::Closed { stream, reason } if stream == r => {
            why = Some(reason);
            true
        }
        _ => false,
    })
    .await;
    assert_eq!(why, Some(reason::REFUSED));
}

#[tokio::test]
async fn a_v2_client_with_the_password_reaches_udp() {
    let (relay, echo) = (relay(Some(("alice", "s3cret"))).await, udp_echo().await);
    let mut ws = open(relay, "http://localhost:5173", true).await.unwrap();
    let mut c = Client::new(Some(Credentials {
        user: "alice".into(),
        password: "s3cret".into(),
    }));
    run(&mut ws, &mut c, |e| e == Event::Ready { version: 2 }).await;
    let s = c.connect(StreamKind::Udp, "127.0.0.1", echo.port());
    c.send(s, b"datagram one");
    c.send(s, b"datagram two");
    let mut got = Vec::new();
    let mut opened = false;
    run(&mut ws, &mut c, |e| {
        match e {
            Event::Opened { stream } => opened = stream == s,
            Event::Data { data, .. } => got.push(data),
            _ => {}
        }
        got.len() == 2
    })
    .await;
    assert!(opened, "the open confirmation (v2)");
    assert_eq!(got, [b"datagram one".to_vec(), b"datagram two".to_vec()]);
}

#[tokio::test]
async fn the_relay_refuses_what_it_must() {
    let relay = relay(Some(("alice", "s3cret"))).await;
    // another site's page
    assert!(
        open(relay, "https://evil.example", true)
            .await
            .unwrap_err()
            .contains("403")
    );
    // a wrong password
    let mut ws = open(relay, "http://localhost:5173", true).await.unwrap();
    let mut c = Client::new(Some(Credentials {
        user: "alice".into(),
        password: "guess".into(),
    }));
    let mut why = None;
    run(&mut ws, &mut c, |e| match e {
        Event::Refused { reason } => {
            why = Some(reason);
            true
        }
        _ => false,
    })
    .await;
    assert_eq!(why, Some(reason::AUTH_INVALID));
    // v1 cannot give a password
    let mut ws = open(relay, "http://localhost:5173", false).await.unwrap();
    let mut c = Client::new(None);
    let mut why = None;
    run(&mut ws, &mut c, |e| match e {
        Event::Refused { reason } => {
            why = Some(reason);
            true
        }
        _ => false,
    })
    .await;
    assert_eq!(why, Some(reason::AUTH_REQUIRED));
}

/// A relay others reach, as `tm-relay` sets it up by default: open to every page, and not to this machine.
#[tokio::test]
async fn a_relay_for_others_does_not_reach_inside() {
    let (relay, echo) = (relay_with(None, None, true).await, tcp_echo().await);
    let mut ws = open(relay, "https://any-site.example", true).await.unwrap();
    let mut c = Client::new(None);
    run(&mut ws, &mut c, |e| e == Event::Ready { version: 2 }).await;
    for host in ["127.0.0.1", "localhost"] {
        let s = c.connect(StreamKind::Tcp, host, echo.port());
        let mut why = None;
        run(&mut ws, &mut c, |e| match e {
            Event::Closed { stream, reason } if stream == s => {
                why = Some(reason);
                true
            }
            _ => false,
        })
        .await;
        assert_eq!(why, Some(reason::BLOCKED), "{host}");
    }
    let inside = [
        "10.1.2.3",
        "172.16.0.1",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "::1",
        "fd00::1",
        "fe80::1",
        "::ffff:127.0.0.1",
    ];
    for a in inside {
        assert!(is_inside(a.parse().unwrap()), "{a}");
    }
    for a in ["1.1.1.1", "151.101.2.132", "2a04:4e42::644"] {
        assert!(!is_inside(a.parse().unwrap()), "{a}");
    }
}

/// A download through the relay, as the page does it: Wisp, then TLS and HTTP in the client. Needs the internet:
/// `cargo test -p tm-relay -- --ignored`.
async fn fetch_through(
    relay: SocketAddr,
    url: &str,
    range: Option<u64>,
    limit: usize,
) -> (Option<u64>, String, Vec<u8>) {
    use tm_download::{Download, Event as Dl, tls_config};
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    let mut ws = open(relay, "http://localhost:5173", true).await.unwrap();
    let mut c = Client::new(None);
    let mut d = Download::new(url, range, false, tls_config(now)).unwrap();
    let (mut stream, mut total, mut final_url, mut body) = (0, None, String::new(), Vec::new());
    loop {
        while let Some(e) = d.next_event() {
            match e {
                Dl::Connect { host, port } => {
                    if stream != 0 {
                        c.close(stream, reason::VOLUNTARY);
                    }
                    stream = c.connect(StreamKind::Tcp, &host, port);
                }
                Dl::Started { total: t, url } => (total, final_url) = (t, url),
                Dl::Body(b) => body.extend(b),
                Dl::Done => return (total, final_url, body),
                Dl::Failed(why) => panic!("{url}: {why}"),
            }
        }
        if body.len() >= limit {
            return (total, final_url, body);
        }
        let out = d.take_output();
        if !out.is_empty() {
            c.send(stream, &out);
        }
        while let Some(m) = c.take_message() {
            ws.send(Message::Binary(m.into())).await.unwrap();
        }
        let mut fed = false;
        while let Some(e) = c.next_event() {
            match e {
                Event::Data { stream: s, data } if s == stream => d.input(&data),
                Event::Closed { stream: s, .. } if s == stream => d.closed(),
                Event::Refused { reason } => panic!("refused: {}", reason::describe(reason)),
                _ => continue,
            }
            fed = true;
        }
        // (what the download made of it is sent before waiting for more)
        if fed {
            continue;
        }
        match timeout(Duration::from_secs(30), ws.next())
            .await
            .expect("data in time")
        {
            Some(Ok(Message::Binary(b))) => c.receive(&b).unwrap(),
            Some(Ok(_)) => {}
            _ => c.disconnected(),
        }
    }
}

#[tokio::test]
#[ignore = "needs the internet"]
async fn downloads_from_servers_that_refuse_cors() {
    let relay = relay(None).await;
    let (total, url, body) = fetch_through(
        relay,
        "https://cloud-images.ubuntu.com/releases/26.04/release/ubuntu-26.04-server-cloudimg-amd64.img",
        None,
        1 << 20,
    )
    .await;
    assert_eq!(&body[..4], b"QFI\xfb", "a qcow2 image");
    assert!(total.unwrap() > 500 << 20);
    assert!(url.contains("resolute"), "followed the redirect: {url}");
    let (total, url, body) = fetch_through(
        relay,
        "https://cdimage.debian.org/debian-cd/current/amd64/iso-cd/debian-13.8.0-amd64-netinst.iso",
        Some(0x8000),
        2048,
    )
    .await;
    assert_eq!(
        &body[1..6],
        b"CD001",
        "the ISO 9660 volume descriptor at 32 KiB"
    );
    assert_eq!(total, Some(794_820_608));
    assert!(
        !url.contains("cdimage.debian.org"),
        "followed the redirect to a mirror: {url}"
    );
}
