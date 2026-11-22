//! The relay: a Wisp server. A page opens one WebSocket to it and asks, stream by stream,
//! for TCP connections and UDP sockets to destinations outside; the relay makes them and carries the bytes both ways.
//! Wisp (v1 and v2.1) is from its specification only, through `tm-relay-proto`.
//!
//! Who may use it is the host's choice. A relay on this machine only (loopback) refuses pages of other sites: a
//! browser lets any web page open a WebSocket to it (there is no CORS for WebSockets), and such a relay reaches this
//! machine's own services. A relay others reach may be open to anyone, or ask for a user name and password (Wisp v2's
//! password extension; v1 has none, so such a relay refuses v1). By default a relay others reach does not connect to
//! addresses inside the machine it runs on (loopback, private and link-local networks, cloud metadata): its users'
//! guests would otherwise reach the host's own network.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tm_relay_proto::{Extension, Packet, StreamKind, extension, read_credentials, reason};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http;

/// How long a connection, a name lookup or a client's handshake may take.
const WAIT: Duration = Duration::from_secs(10);
/// A UDP stream nothing passed through for this long is closed.
const UDP_IDLE: Duration = Duration::from_secs(120);
/// The most bytes read from a destination for one DATA packet.
const READ_SIZE: usize = 32 * 1024;

pub struct Config {
    /// the `Origin` values of the pages allowed to use the relay (a handshake without `Origin` is not from a browser
    /// and is allowed); none: every page
    pub origins: Option<Vec<String>>,
    /// refuse destinations inside the relay's machine and its networks
    pub block_private: bool,
    /// a user name and password every client must give
    pub credentials: Option<(String, String)>,
    /// how many TCP DATA packets of a stream the relay takes before its next CONTINUE
    pub buffer: u32,
    /// log connections and failures to stderr
    pub verbose: bool,
}

/// Serve WebSocket connections from `listener` (TLS ones if `tls` is given) until it fails.
pub async fn serve(
    listener: TcpListener,
    tls: Option<tokio_rustls::TlsAcceptor>,
    config: Arc<Config>,
) -> std::io::Result<()> {
    loop {
        let (tcp, peer) = listener.accept().await?;
        let (config, tls) = (config.clone(), tls.clone());
        tokio::spawn(async move {
            let _ = tcp.set_nodelay(true);
            let result = match tls {
                Some(acceptor) => match acceptor.accept(tcp).await {
                    Ok(stream) => connection(stream, config.clone()).await,
                    Err(e) => Err(format!("TLS: {e}")),
                },
                None => connection(tcp, config.clone()).await,
            };
            if config.verbose {
                match result {
                    Ok(()) => eprintln!("[relay] {peer}: closed"),
                    Err(e) => eprintln!("[relay] {peer}: {e}"),
                }
            }
        });
    }
}

/// Compare without telling, by the time taken, how much of a secret matched.
fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

// (the handshake callback's error type is the WebSocket library's own)
#[allow(clippy::result_large_err)]
async fn connection<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    io: S,
    config: Arc<Config>,
) -> Result<(), String> {
    // the handshake: the page's origin, and v2 if a subprotocol is asked for (the reply must name it, or a browser
    // drops the connection)
    let v2 = Arc::new(AtomicBool::new(false));
    let origins = config.origins.clone();
    let asked_v2 = v2.clone();
    let callback =
        move |request: &Request, mut response: Response| -> Result<Response, ErrorResponse> {
            if let (Some(origins), Some(origin)) =
                (&origins, request.headers().get(http::header::ORIGIN))
            {
                let origin = origin.to_str().unwrap_or("");
                if !origins.iter().any(|allowed| allowed == origin) {
                    return Err(http::Response::builder()
                        .status(http::StatusCode::FORBIDDEN)
                        .body(Some(format!(
                            "This relay does not serve pages of {origin}."
                        )))
                        .unwrap());
                }
            }
            if let Some(asked) = request.headers().get(http::header::SEC_WEBSOCKET_PROTOCOL) {
                let first = asked
                    .to_str()
                    .unwrap_or("")
                    .split(',')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_owned();
                if let Ok(value) = first.parse() {
                    response
                        .headers_mut()
                        .insert(http::header::SEC_WEBSOCKET_PROTOCOL, value);
                    asked_v2.store(true, Ordering::SeqCst);
                }
            }
            Ok(response)
        };
    let ws = tokio_tungstenite::accept_hdr_async(io, callback)
        .await
        .map_err(|e| format!("WebSocket: {e}"))?;
    let v2 = v2.load(Ordering::SeqCst);
    let (mut sink, mut source) = ws.split();

    // one task writes every message; the streams' tasks wait for it (a slow page slows the reading of destinations)
    let (out, mut outgoing) = mpsc::channel::<Vec<u8>>(256);
    let writer = tokio::spawn(async move {
        while let Some(message) = outgoing.recv().await {
            if sink.send(Message::Binary(message.into())).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });
    let send = |packet: Packet<'_>| {
        let out = out.clone();
        let bytes = packet.encode();
        async move { out.send(bytes).await.is_ok() }
    };

    let mut confirm = false;
    if v2 {
        let mut extensions = vec![
            Extension {
                id: extension::UDP,
                data: Vec::new(),
            },
            Extension {
                id: extension::OPEN_CONFIRMATION,
                data: Vec::new(),
            },
        ];
        if config.credentials.is_some() {
            extensions.push(Extension {
                id: extension::PASSWORD,
                data: vec![1],
            });
        }
        send(Packet::Info {
            major: 2,
            minor: 1,
            extensions,
        })
        .await;
        let answer = match timeout(WAIT, source.next()).await {
            Ok(Some(Ok(Message::Binary(b)))) => b,
            _ => return Err("the client did not answer the handshake".into()),
        };
        let refusal = match Packet::decode(&answer) {
            Ok(Packet::Info { extensions, .. }) => {
                confirm = extensions
                    .iter()
                    .any(|e| e.id == extension::OPEN_CONFIRMATION);
                match &config.credentials {
                    None => None,
                    Some((user, password)) => {
                        match extensions
                            .iter()
                            .find(|e| e.id == extension::PASSWORD)
                            .and_then(|e| read_credentials(&e.data))
                        {
                            None => Some(reason::AUTH_REQUIRED),
                            Some((u, p)) if !(same(&u, user) && same(&p, password)) => {
                                Some(reason::AUTH_INVALID)
                            }
                            Some(_) => None,
                        }
                    }
                }
            }
            Ok(Packet::Close { stream: 0, .. }) => {
                return Err("the client gave up the handshake".into());
            }
            _ => Some(reason::INCOMPATIBLE_EXTENSIONS),
        };
        if let Some(why) = refusal {
            send(Packet::Close {
                stream: 0,
                reason: why,
            })
            .await;
            drop(out);
            let _ = writer.await;
            return Err(format!("refused: {}", reason::describe(why)));
        }
    } else if config.credentials.is_some() {
        // (v1 has no way to give a password)
        send(Packet::Close {
            stream: 0,
            reason: reason::AUTH_REQUIRED,
        })
        .await;
        drop(out);
        let _ = writer.await;
        return Err("refused a Wisp v1 client: this relay needs a password (v2)".into());
    }
    send(Packet::Continue {
        stream: 0,
        buffer: config.buffer,
    })
    .await;

    let (done, mut ended) = mpsc::unbounded_channel::<u32>();
    let mut streams: HashMap<u32, mpsc::UnboundedSender<Vec<u8>>> = HashMap::new();
    loop {
        tokio::select! {
            message = source.next() => {
                let data = match message {
                    Some(Ok(Message::Binary(b))) => b,
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => continue,
                };
                match Packet::decode(&data) {
                    Ok(Packet::Connect { stream, kind, port, host }) => {
                        if stream == 0 || streams.contains_key(&stream) {
                            continue;
                        }
                        let (to_stream, from_client) = mpsc::unbounded_channel();
                        streams.insert(stream, to_stream);
                        let job = StreamJob {
                            id: stream,
                            host: host.to_owned(),
                            port,
                            from_client,
                            out: out.clone(),
                            buffer: config.buffer,
                            confirm,
                            block_private: config.block_private,
                        };
                        let done = done.clone();
                        tokio::spawn(async move {
                            let id = job.id;
                            let out = job.out.clone();
                            let why = match kind {
                                StreamKind::Tcp => tcp_stream(job).await,
                                StreamKind::Udp => udp_stream(job).await,
                            };
                            if let Some(why) = why {
                                let _ = out.send(Packet::Close { stream: id, reason: why }.encode()).await;
                            }
                            let _ = done.send(id);
                        });
                    }
                    Ok(Packet::Data { stream, data }) => {
                        if let Some(to_stream) = streams.get(&stream) {
                            let _ = to_stream.send(data.to_vec());
                        }
                    }
                    // (dropping the stream's sender ends its task, which closes the socket)
                    Ok(Packet::Close { stream, .. }) => {
                        streams.remove(&stream);
                    }
                    _ => {}
                }
            }
            Some(stream) = ended.recv() => {
                streams.remove(&stream);
            }
        }
    }
    drop(streams);
    drop(out);
    let _ = writer.await;
    Ok(())
}

struct StreamJob {
    id: u32,
    host: String,
    port: u16,
    from_client: mpsc::UnboundedReceiver<Vec<u8>>,
    out: mpsc::Sender<Vec<u8>>,
    buffer: u32,
    confirm: bool,
    block_private: bool,
}

/// An address inside a machine or its networks: loopback, private, link-local (cloud metadata), shared, unspecified,
/// broadcast and multicast; IPv6's loopback, unique-local and link-local, and IPv4 addresses mapped into IPv6.
pub fn is_inside(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(a) => {
            let o = a.octets();
            a.is_loopback()
                || a.is_private()
                || a.is_link_local()
                || a.is_unspecified()
                || a.is_broadcast()
                || a.is_multicast()
                || o[0] == 0
                || (o[0] == 100 && o[1] & 0xc0 == 64)
        }
        IpAddr::V6(a) => {
            let first = a.segments()[0];
            a.is_loopback()
                || a.is_unspecified()
                || a.is_multicast()
                || first & 0xfe00 == 0xfc00
                || first & 0xffc0 == 0xfe80
                || a.to_ipv4_mapped()
                    .is_some_and(|v4| is_inside(IpAddr::V4(v4)))
        }
    }
}

/// The destination's addresses (those allowed), or why there are none. The check is on the addresses connected to,
/// after the name is resolved, so a name that resolves inside is refused too.
async fn resolve(host: &str, port: u16, block_private: bool) -> Result<Vec<SocketAddr>, u8> {
    if port == 0 || host.is_empty() {
        return Err(reason::INVALID);
    }
    match timeout(WAIT, tokio::net::lookup_host((host, port))).await {
        Err(_) => Err(reason::TIMED_OUT),
        Ok(Err(_)) => Err(reason::UNREACHABLE),
        Ok(Ok(addresses)) => {
            let all: Vec<SocketAddr> = addresses.collect();
            if all.is_empty() {
                return Err(reason::UNREACHABLE);
            }
            let allowed: Vec<SocketAddr> = all
                .into_iter()
                .filter(|a| !(block_private && is_inside(a.ip())))
                .collect();
            if allowed.is_empty() {
                Err(reason::BLOCKED)
            } else {
                Ok(allowed)
            }
        }
    }
}

/// A TCP stream until it ends. Some(reason): the CLOSE to send; None: the client closed it.
async fn tcp_stream(mut job: StreamJob) -> Option<u8> {
    let addresses = match resolve(&job.host, job.port, job.block_private).await {
        Ok(a) => a,
        Err(why) => return Some(why),
    };
    let mut failure = reason::UNREACHABLE;
    let mut socket = None;
    for address in addresses {
        match timeout(WAIT, TcpStream::connect(address)).await {
            Ok(Ok(s)) => {
                socket = Some(s);
                break;
            }
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                failure = reason::REFUSED
            }
            Ok(Err(_)) => failure = reason::UNREACHABLE,
            Err(_) => failure = reason::TIMED_OUT,
        }
    }
    let Some(socket) = socket else {
        return Some(failure);
    };
    let _ = socket.set_nodelay(true);
    let continue_packet = Packet::Continue {
        stream: job.id,
        buffer: job.buffer,
    }
    .encode();
    if job.confirm && job.out.send(continue_packet.clone()).await.is_err() {
        return None;
    }
    let (mut from_destination, mut to_destination) = socket.into_split();
    let mut buf = vec![0u8; READ_SIZE];
    let mut taken = 0u32;
    loop {
        tokio::select! {
            read = from_destination.read(&mut buf) => match read {
                Ok(0) => return Some(reason::VOLUNTARY),
                Ok(n) => {
                    if job.out.send(Packet::Data { stream: job.id, data: &buf[..n] }.encode()).await.is_err() {
                        return None;
                    }
                }
                Err(_) => return Some(reason::NETWORK_ERROR),
            },
            data = job.from_client.recv() => match data {
                None => return None,
                Some(data) => {
                    if to_destination.write_all(&data).await.is_err() {
                        return Some(reason::NETWORK_ERROR);
                    }
                    // the client may send another buffer's worth once half of this one is through
                    taken += 1;
                    if taken >= (job.buffer / 2).max(1) {
                        taken = 0;
                        if job.out.send(continue_packet.clone()).await.is_err() {
                            return None;
                        }
                    }
                }
            },
        }
    }
}

/// A UDP stream: each DATA one datagram each way, until the client closes it or it is idle.
async fn udp_stream(mut job: StreamJob) -> Option<u8> {
    let address = match resolve(&job.host, job.port, job.block_private).await {
        Ok(a) => a[0],
        Err(why) => return Some(why),
    };
    let local = if address.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let Ok(socket) = UdpSocket::bind(local).await else {
        return Some(reason::NETWORK_ERROR);
    };
    if socket.connect(address).await.is_err() {
        return Some(reason::UNREACHABLE);
    }
    if job.confirm
        && job
            .out
            .send(
                Packet::Continue {
                    stream: job.id,
                    buffer: job.buffer,
                }
                .encode(),
            )
            .await
            .is_err()
    {
        return None;
    }
    let mut buf = vec![0u8; 65536];
    let mut idle_until = Instant::now() + UDP_IDLE;
    loop {
        tokio::select! {
            received = socket.recv(&mut buf) => {
                // (an error is an ICMP answer to an earlier datagram: the guest's protocol deals with the loss)
                if let Ok(n) = received {
                    idle_until = Instant::now() + UDP_IDLE;
                    if job.out.send(Packet::Data { stream: job.id, data: &buf[..n] }.encode()).await.is_err() {
                        return None;
                    }
                }
            }
            data = job.from_client.recv() => match data {
                None => return None,
                Some(data) => {
                    idle_until = Instant::now() + UDP_IDLE;
                    let _ = socket.send(&data).await;
                }
            },
            _ = sleep_until(idle_until) => return Some(reason::VOLUNTARY),
        }
    }
}

#[cfg(test)]
mod tests;
