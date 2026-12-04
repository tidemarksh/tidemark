//! The gateway against a guest that is a second smoltcp stack (on IP; the Ethernet header is added and taken off here).

use super::*;
use smoltcp::socket::tcp as guest_tcp;
use smoltcp::wire::IpEndpoint;

const GW_MAC: [u8; 6] = [2, 0, 0, 0, 0, 1];
const GUEST_MAC: [u8; 6] = [0x52, 0x54, 0, 0, 0, 5];
const GUEST: Ipv4Addr = Ipv4Addr::new(10, 0, 1, 5);
const SITE: Ipv4Addr = Ipv4Addr::new(93, 184, 216, 34);

struct Guest {
    iface: Interface,
    sockets: SocketSet<'static>,
    queues: Queues,
}

impl Guest {
    fn new() -> Guest {
        let mut queues = Queues::default();
        let mut iface = Interface::new(IfaceConfig::new(HardwareAddress::Ip), &mut queues, now(0));
        iface.update_ip_addrs(|a| {
            let _ = a.push(IpCidr::Ipv4(Ipv4Cidr::new(GUEST, 24)));
        });
        let _ = iface
            .routes_mut()
            .add_default_ipv4_route(Ipv4Addr::new(10, 0, 1, 1));
        Guest {
            iface,
            sockets: SocketSet::new(Vec::new()),
            queues,
        }
    }
}

/// Run both sides until nothing moves; the gateway's actions.
fn run(g: &mut Gateway, guest: &mut Guest, t: u64) -> Vec<Action> {
    let mut actions = Vec::new();
    for _ in 0..50 {
        guest
            .iface
            .poll(now(t), &mut guest.queues, &mut guest.sockets);
        let mut moved = false;
        while let Some(packet) = guest.queues.tx.pop_front() {
            let frame = g.ethernet_to_gateway(&packet);
            assert!(
                g.take_frame(&frame, t),
                "the gateway takes what goes outside"
            );
            moved = true;
        }
        g.poll(t, |_| usize::MAX);
        while let Some(frame) = g.next_frame() {
            let eth = EthernetFrame::new_checked(&frame[..]).unwrap();
            assert_eq!(eth.dst_addr(), EthernetAddress(GUEST_MAC));
            guest.queues.rx.push_back(eth.payload().to_vec());
            moved = true;
        }
        actions.extend(std::iter::from_fn(|| g.next_action()));
        if !moved {
            break;
        }
    }
    actions
}

impl Gateway {
    /// (for the tests: a packet from the guest, as its card frames it)
    fn ethernet_to_gateway(&self, packet: &[u8]) -> Vec<u8> {
        let repr = EthernetRepr {
            src_addr: EthernetAddress(self.guest_mac),
            dst_addr: EthernetAddress(self.gateway_mac),
            ethertype: EthernetProtocol::Ipv4,
        };
        let mut frame = vec![0u8; repr.buffer_len() + packet.len()];
        let mut eth = EthernetFrame::new_unchecked(&mut frame);
        repr.emit(&mut eth);
        eth.payload_mut().copy_from_slice(packet);
        frame
    }
}

#[test]
fn a_guest_connection_becomes_a_stream() {
    let mut g = Gateway::new(Ipv4Addr::new(10, 0, 1, 0), 24, GW_MAC, GUEST_MAC, 0);
    let mut guest = Guest::new();
    let socket = guest_tcp::Socket::new(
        guest_tcp::SocketBuffer::new(vec![0; 65536]),
        guest_tcp::SocketBuffer::new(vec![0; 65536]),
    );
    let h = guest.sockets.add(socket);
    let cx = guest.iface.context();
    guest
        .sockets
        .get_mut::<guest_tcp::Socket>(h)
        .connect(cx, IpEndpoint::new(SITE.into(), 80), 49152)
        .unwrap();
    let actions = run(&mut g, &mut guest, 1);
    assert_eq!(
        actions,
        [Action::Open {
            id: 1,
            kind: Kind::Tcp,
            host: SITE,
            port: 80
        }]
    );
    assert_eq!(
        guest.sockets.get::<guest_tcp::Socket>(h).state(),
        guest_tcp::State::Established
    );
    // the guest's request goes to the stream
    guest
        .sockets
        .get_mut::<guest_tcp::Socket>(h)
        .send_slice(b"GET / HTTP/1.1\r\n\r\n")
        .unwrap();
    let actions = run(&mut g, &mut guest, 2);
    assert_eq!(
        actions,
        [Action::Send {
            id: 1,
            data: b"GET / HTTP/1.1\r\n\r\n".to_vec()
        }]
    );
    // the answer, larger than a segment, then the destination's end: the guest reads it all, then sees the end
    let answer: Vec<u8> = (0..100_000u32).map(|k| k as u8).collect();
    g.data(1, &answer, 3);
    g.closed(1, true);
    let mut got = Vec::new();
    for t in 3..40 {
        run(&mut g, &mut guest, t);
        let s = guest.sockets.get_mut::<guest_tcp::Socket>(h);
        while s.can_recv() {
            s.recv(|b| {
                got.extend_from_slice(b);
                (b.len(), ())
            })
            .unwrap();
        }
    }
    assert_eq!(got, answer);
    assert!(
        !guest.sockets.get::<guest_tcp::Socket>(h).may_recv(),
        "the guest saw the end (FIN)"
    );
}

#[test]
fn a_failed_stream_resets_the_connection() {
    let mut g = Gateway::new(Ipv4Addr::new(10, 0, 1, 0), 24, GW_MAC, GUEST_MAC, 0);
    let mut guest = Guest::new();
    let h = guest.sockets.add(guest_tcp::Socket::new(
        guest_tcp::SocketBuffer::new(vec![0; 4096]),
        guest_tcp::SocketBuffer::new(vec![0; 4096]),
    ));
    let cx = guest.iface.context();
    guest
        .sockets
        .get_mut::<guest_tcp::Socket>(h)
        .connect(cx, IpEndpoint::new(SITE.into(), 22), 49153)
        .unwrap();
    run(&mut g, &mut guest, 1);
    g.closed(1, false);
    run(&mut g, &mut guest, 2);
    assert_eq!(
        guest.sockets.get::<guest_tcp::Socket>(h).state(),
        guest_tcp::State::Closed,
        "a reset"
    );
}

/// DNS: outside names to the resolver, answered as by the gateway; the network's own names are not taken.
#[test]
fn dns_and_udp() {
    let mut g = Gateway::new(Ipv4Addr::new(10, 0, 1, 0), 24, GW_MAC, GUEST_MAC, 0);
    let query = |name: &str| {
        let mut q = vec![0x12, 0x34, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        for label in name.split('.') {
            q.push(label.len() as u8);
            q.extend_from_slice(label.as_bytes());
        }
        q.extend_from_slice(&[0, 0, 1, 0, 1]);
        q
    };
    let to_gateway = |g: &Gateway, data: &[u8]| {
        g.ethernet_to_gateway(&udp_packet(
            (GUEST, 40000),
            (Ipv4Addr::new(10, 0, 1, 1), 53),
            data,
        ))
    };
    assert!(!g.take_frame(&to_gateway(&g, &query("box")), 1));
    assert!(!g.take_frame(&to_gateway(&g, &query("box.tidemark.internal")), 1));
    let q = query("deb.debian.org");
    assert!(g.take_frame(&to_gateway(&g, &q), 1));
    assert_eq!(
        std::iter::from_fn(|| g.next_action()).collect::<Vec<_>>(),
        [
            Action::Open {
                id: 1,
                kind: Kind::Udp,
                host: RESOLVER,
                port: 53
            },
            Action::Send { id: 1, data: q }
        ]
    );
    g.data(1, b"the answer", 2);
    let frame = g.next_frame().unwrap();
    let eth = EthernetFrame::new_checked(&frame[..]).unwrap();
    let ip = Ipv4Packet::new_checked(eth.payload()).unwrap();
    let udp = UdpPacket::new_checked(ip.payload()).unwrap();
    assert_eq!(
        (ip.src_addr(), udp.src_port(), ip.dst_addr(), udp.dst_port()),
        (Ipv4Addr::new(10, 0, 1, 1), 53, GUEST, 40000)
    );
    assert!(udp.verify_checksum(&ip.src_addr().into(), &ip.dst_addr().into()));
    assert_eq!(udp.payload(), b"the answer");
    // other UDP goes to its destination; nothing to the network's own addresses
    let ntp = g.ethernet_to_gateway(&udp_packet(
        (GUEST, 123),
        (Ipv4Addr::new(162, 159, 200, 1), 123),
        b"ntp",
    ));
    assert!(g.take_frame(&ntp, 3));
    assert!(matches!(
        g.next_action(),
        Some(Action::Open {
            kind: Kind::Udp,
            port: 123,
            ..
        })
    ));
    let neighbour = g.ethernet_to_gateway(&udp_packet(
        (GUEST, 9),
        (Ipv4Addr::new(10, 0, 1, 7), 9),
        b"x",
    ));
    assert!(!g.take_frame(&neighbour, 3));
}

#[test]
fn the_page_connects_to_a_guests_server() {
    let mut g = Gateway::new(Ipv4Addr::new(10, 0, 1, 0), 24, GW_MAC, GUEST_MAC, 0);
    let mut guest = Guest::new();
    let socket = guest_tcp::Socket::new(
        guest_tcp::SocketBuffer::new(vec![0; 65536]),
        guest_tcp::SocketBuffer::new(vec![0; 65536]),
    );
    let h = guest.sockets.add(socket);
    guest
        .sockets
        .get_mut::<guest_tcp::Socket>(h)
        .listen(8080)
        .unwrap();
    assert_eq!(
        g.connect_guest(8080, 0),
        None,
        "the guest's address is not known yet"
    );
    // (its DHCP request says its address, though it sends nothing out)
    assert!(
        !g.take_frame(&dhcp_request(GUEST), 0),
        "the request is the network's"
    );
    assert_eq!(g.guest_ip, Some(GUEST));
    let id = g.connect_guest(8080, 1).unwrap();
    // the page's request reaches the guest's server once it accepted
    g.data(id, b"GET / HTTP/1.1\r\n\r\n", 1);
    let mut taken = Vec::new();
    for t in 1..10 {
        run_inbound(&mut g, &mut guest, t);
        let s = guest.sockets.get_mut::<guest_tcp::Socket>(h);
        while s.can_recv() {
            s.recv(|b| {
                taken.extend_from_slice(b);
                (b.len(), ())
            })
            .unwrap();
        }
    }
    assert_eq!(taken, b"GET / HTTP/1.1\r\n\r\n");
    // the server's answer, then its end, go to the page
    let s = guest.sockets.get_mut::<guest_tcp::Socket>(h);
    s.send_slice(b"HTTP/1.1 200 OK\r\n\r\nhello").unwrap();
    s.close();
    let mut actions = Vec::new();
    for t in 10..20 {
        actions.extend(run_inbound(&mut g, &mut guest, t));
    }
    let data: Vec<u8> = actions
        .iter()
        .filter_map(|a| match a {
            Action::Send { id: i, data } if *i == id => Some(data.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(data, b"HTTP/1.1 200 OK\r\n\r\nhello");
    assert!(
        !actions.iter().any(|a| matches!(a, Action::Open { .. })),
        "nothing goes to the relay"
    );
    assert!(
        actions.contains(&Action::Close { id }),
        "the page hears the server's end"
    );
    // the page's end finishes the connection: the gateway lets go of it
    g.closed(id, true);
    for t in 20..30 {
        run_inbound(&mut g, &mut guest, t);
    }
    assert!(g.tcp.is_empty());
}

#[test]
fn the_relays_end_leaves_the_pages_connection_to_the_guest() {
    let mut g = Gateway::new(Ipv4Addr::new(10, 0, 1, 0), 24, GW_MAC, GUEST_MAC, 0);
    let mut guest = Guest::new();
    let tcp_socket = || {
        guest_tcp::Socket::new(
            guest_tcp::SocketBuffer::new(vec![0; 65536]),
            guest_tcp::SocketBuffer::new(vec![0; 65536]),
        )
    };
    let server = guest.sockets.add(tcp_socket());
    guest
        .sockets
        .get_mut::<guest_tcp::Socket>(server)
        .listen(25565)
        .unwrap();
    // a connection of the guest's own, out through the relay
    let out = guest.sockets.add(tcp_socket());
    let cx = guest.iface.context();
    guest
        .sockets
        .get_mut::<guest_tcp::Socket>(out)
        .connect(cx, IpEndpoint::new(SITE.into(), 80), 49152)
        .unwrap();
    assert!(!g.take_frame(&dhcp_request(GUEST), 0));
    let id = g.connect_guest(25565, 1).unwrap();
    let mut actions = Vec::new();
    for t in 1..10 {
        actions.extend(run_inbound(&mut g, &mut guest, t));
    }
    assert!(matches!(actions[..], [Action::Open { port: 80, .. }]));
    let state = |guest: &Guest, h| guest.sockets.get::<guest_tcp::Socket>(h).state();
    assert_eq!(state(&guest, server), guest_tcp::State::Established);
    assert_eq!(state(&guest, out), guest_tcp::State::Established);
    // the relay's connection ends: the guest's own connection is reset, the page's is not, and the page is told nothing
    g.reset();
    let mut actions = Vec::new();
    for t in 10..20 {
        actions.extend(run_inbound(&mut g, &mut guest, t));
    }
    assert_eq!(state(&guest, out), guest_tcp::State::Closed);
    assert_eq!(state(&guest, server), guest_tcp::State::Established);
    assert!(actions.is_empty(), "{actions:?}");
    // and it goes on both ways
    g.data(id, b"after", 20);
    let s = guest.sockets.get_mut::<guest_tcp::Socket>(server);
    s.send_slice(b"back").unwrap();
    let mut actions = Vec::new();
    for t in 20..30 {
        actions.extend(run_inbound(&mut g, &mut guest, t));
    }
    let mut taken = Vec::new();
    let s = guest.sockets.get_mut::<guest_tcp::Socket>(server);
    while s.can_recv() {
        s.recv(|b| {
            taken.extend_from_slice(b);
            (b.len(), ())
        })
        .unwrap();
    }
    assert_eq!(taken, b"after");
    assert_eq!(
        actions,
        [Action::Send {
            id,
            data: b"back".to_vec()
        }]
    );
}

#[test]
fn the_page_exchanges_datagrams_with_a_guests_port() {
    let gateway = Ipv4Addr::new(10, 0, 1, 1);
    let mut g = Gateway::new(Ipv4Addr::new(10, 0, 1, 0), 24, GW_MAC, GUEST_MAC, 0);
    assert_eq!(
        g.connect_guest_udp(19132, 0),
        None,
        "the guest's address is not known yet"
    );
    assert!(!g.take_frame(&dhcp_request(GUEST), 0));
    let id = g.connect_guest_udp(19132, 1).unwrap();
    // the page's datagram reaches the guest's port, from a port of the gateway's address
    g.data(id, b"ping", 1);
    let frame = g.next_frame().unwrap();
    let eth = EthernetFrame::new_checked(&frame[..]).unwrap();
    assert_eq!(eth.dst_addr(), EthernetAddress(GUEST_MAC));
    let ip = Ipv4Packet::new_checked(eth.payload()).unwrap();
    let udp = UdpPacket::new_checked(ip.payload()).unwrap();
    assert_eq!(
        (ip.src_addr(), ip.dst_addr(), udp.dst_port()),
        (gateway, GUEST, 19132)
    );
    assert!(udp.verify_checksum(&ip.src_addr().into(), &ip.dst_addr().into()));
    assert_eq!(udp.payload(), b"ping");
    let local = udp.src_port();
    // the guest's answer from that port goes to the page, a datagram as it was, and nothing to the relay
    let answer = |g: &Gateway, from: u16, data: &[u8]| {
        g.ethernet_to_gateway(&udp_packet((GUEST, from), (gateway, local), data))
    };
    let pong = answer(&g, 19132, b"pong");
    assert!(g.take_frame(&pong, 2));
    let other = answer(&g, 19133, b"from another port");
    assert!(
        !g.take_frame(&other, 2),
        "only the port the page exchanges with"
    );
    assert_eq!(
        std::iter::from_fn(|| g.next_action()).collect::<Vec<_>>(),
        [Action::Send {
            id,
            data: b"pong".to_vec()
        }]
    );
    // the relay's connection ending does not end it
    g.reset();
    g.data(id, b"still", 3);
    assert!(g.next_frame().is_some());
    // nothing either way for a while: its end goes to the page, and the gateway lets go of it
    g.poll(3 + UDP_IDLE_MS + 1, |_| usize::MAX);
    assert_eq!(g.next_action(), Some(Action::Close { id }));
    assert!(g.udp.is_empty());
    // the page's own end lets go of one at once
    let id = g.connect_guest_udp(19132, 4).unwrap();
    g.closed(id, true);
    assert!(g.udp.is_empty());
}

/// As `run`, for a guest whose packets go to the gateway's own address (a connection the page opened).
fn run_inbound(g: &mut Gateway, guest: &mut Guest, t: u64) -> Vec<Action> {
    let mut actions = Vec::new();
    for _ in 0..50 {
        guest
            .iface
            .poll(now(t), &mut guest.queues, &mut guest.sockets);
        let mut moved = false;
        while let Some(packet) = guest.queues.tx.pop_front() {
            let frame = g.ethernet_to_gateway(&packet);
            assert!(
                g.take_frame(&frame, t),
                "the gateway takes its connection's packets"
            );
            moved = true;
        }
        g.poll(t, |_| usize::MAX);
        while let Some(frame) = g.next_frame() {
            let eth = EthernetFrame::new_checked(&frame[..]).unwrap();
            guest.queues.rx.push_back(eth.payload().to_vec());
            moved = true;
        }
        actions.extend(std::iter::from_fn(|| g.next_action()));
        if !moved {
            break;
        }
    }
    actions
}

/// A DHCP request of the guest's for `ip`, broadcast from no address, as a client in its first lease sends it.
fn dhcp_request(ip: Ipv4Addr) -> Vec<u8> {
    use smoltcp::phy::ChecksumCapabilities;
    use smoltcp::wire::{DhcpMessageType, DhcpPacket, DhcpRepr};
    let dhcp = DhcpRepr {
        message_type: DhcpMessageType::Request,
        transaction_id: 7,
        secs: 0,
        client_hardware_address: EthernetAddress(GUEST_MAC),
        client_ip: Ipv4Addr::UNSPECIFIED,
        your_ip: Ipv4Addr::UNSPECIFIED,
        server_ip: Ipv4Addr::UNSPECIFIED,
        router: None,
        subnet_mask: None,
        relay_agent_ip: Ipv4Addr::UNSPECIFIED,
        broadcast: true,
        requested_ip: Some(ip),
        client_identifier: Some(EthernetAddress(GUEST_MAC)),
        server_identifier: Some(Ipv4Addr::new(10, 0, 1, 1)),
        parameter_request_list: None,
        dns_servers: None,
        max_size: None,
        lease_duration: None,
        renew_duration: None,
        rebind_duration: None,
        additional_options: &[],
    };
    let mut payload = vec![0u8; dhcp.buffer_len()];
    dhcp.emit(&mut DhcpPacket::new_unchecked(&mut payload[..]))
        .unwrap();
    let (src, dst) = (Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST);
    let udp = UdpRepr {
        src_port: 68,
        dst_port: 67,
    };
    let ip_repr = Ipv4Repr {
        src_addr: src,
        dst_addr: dst,
        next_header: IpProtocol::Udp,
        payload_len: udp.header_len() + payload.len(),
        hop_limit: 64,
    };
    let eth = EthernetRepr {
        src_addr: EthernetAddress(GUEST_MAC),
        dst_addr: EthernetAddress::BROADCAST,
        ethertype: EthernetProtocol::Ipv4,
    };
    let mut frame = vec![0u8; eth.buffer_len() + ip_repr.buffer_len() + ip_repr.payload_len];
    let mut e = EthernetFrame::new_unchecked(&mut frame[..]);
    eth.emit(&mut e);
    let mut i = Ipv4Packet::new_unchecked(e.payload_mut());
    ip_repr.emit(&mut i, &ChecksumCapabilities::default());
    udp.emit(
        &mut UdpPacket::new_unchecked(i.payload_mut()),
        &IpAddress::Ipv4(src),
        &IpAddress::Ipv4(dst),
        payload.len(),
        |b| b.copy_from_slice(&payload),
        &ChecksumCapabilities::default(),
    );
    frame
}
