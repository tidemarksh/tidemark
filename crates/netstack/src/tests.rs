use super::*;
use smoltcp::phy::ChecksumCapabilities;
use smoltcp::wire::{ArpOperation, ArpPacket, ArpRepr, Icmpv4Packet, Icmpv4Repr};

const NOW: u64 = 1_800_000_000_000;
const GW_MAC: [u8; 6] = [2, 1, 2, 3, 4, 5];

fn services() -> Services {
    Services::new(
        Config {
            subnet: Ipv4Addr::new(10, 0, 1, 0),
            prefix: 24,
            mac: GW_MAC,
        },
        Vec::new(),
        NOW,
    )
}

/// An Ethernet frame around an IPv4 packet around a UDP datagram.
fn udp_frame(
    src_mac: [u8; 6],
    dst_mac: [u8; 6],
    src: Ipv4Addr,
    dst: Ipv4Addr,
    ports: (u16, u16),
    payload: &[u8],
) -> Vec<u8> {
    let udp = UdpRepr {
        src_port: ports.0,
        dst_port: ports.1,
    };
    let ip = Ipv4Repr {
        src_addr: src,
        dst_addr: dst,
        next_header: IpProtocol::Udp,
        payload_len: 8 + payload.len(),
        hop_limit: 64,
    };
    let eth = EthernetRepr {
        src_addr: EthernetAddress(src_mac),
        dst_addr: EthernetAddress(dst_mac),
        ethertype: EthernetProtocol::Ipv4,
    };
    let mut frame = vec![0u8; 14 + ip.buffer_len() + ip.payload_len];
    let mut e = EthernetFrame::new_unchecked(&mut frame[..]);
    eth.emit(&mut e);
    let mut p = Ipv4Packet::new_unchecked(e.payload_mut());
    ip.emit(&mut p, &ChecksumCapabilities::default());
    let mut u = UdpPacket::new_unchecked(p.payload_mut());
    udp.emit(
        &mut u,
        &src.into(),
        &dst.into(),
        payload.len(),
        |b| b.copy_from_slice(payload),
        &ChecksumCapabilities::default(),
    );
    frame
}

/// A client's DHCP message, with a host name.
fn dhcp_from(
    mac: [u8; 6],
    kind: DhcpMessageType,
    requested: Option<Ipv4Addr>,
    name: &str,
) -> Vec<u8> {
    let options = [DhcpOption {
        kind: 12,
        data: name.as_bytes(),
    }];
    let repr = DhcpRepr {
        message_type: kind,
        transaction_id: 0x1234,
        secs: 0,
        client_hardware_address: EthernetAddress(mac),
        client_ip: Ipv4Addr::UNSPECIFIED,
        your_ip: Ipv4Addr::UNSPECIFIED,
        server_ip: Ipv4Addr::UNSPECIFIED,
        router: None,
        subnet_mask: None,
        relay_agent_ip: Ipv4Addr::UNSPECIFIED,
        broadcast: false,
        requested_ip: requested,
        client_identifier: None,
        server_identifier: None,
        parameter_request_list: Some(&[1, 3, 6, 15]),
        dns_servers: None,
        max_size: None,
        lease_duration: None,
        renew_duration: None,
        rebind_duration: None,
        additional_options: &options,
    };
    let mut payload = vec![0u8; repr.buffer_len()];
    repr.emit(&mut DhcpPacket::new_unchecked(&mut payload[..]))
        .unwrap();
    udp_frame(
        mac,
        [0xff; 6],
        Ipv4Addr::UNSPECIFIED,
        Ipv4Addr::BROADCAST,
        (68, 67),
        &payload,
    )
}

/// The DHCP message in a frame the services sent: its kind, the address, the router, the DNS server.
fn dhcp_reply(frame: &[u8]) -> (DhcpMessageType, Ipv4Addr, Option<Ipv4Addr>, Option<Vec<u8>>) {
    let e = EthernetFrame::new_checked(frame).unwrap();
    assert_eq!(e.dst_addr(), EthernetAddress::BROADCAST);
    let p = Ipv4Packet::new_checked(e.payload()).unwrap();
    let u = UdpPacket::new_checked(p.payload()).unwrap();
    assert_eq!((u.src_port(), u.dst_port()), (67, 68));
    let packet = DhcpPacket::new_checked(u.payload()).unwrap();
    let r = DhcpRepr::parse(&packet).unwrap();
    let dns = packet
        .options()
        .find(|o| o.kind == 6)
        .map(|o| o.data.to_vec());
    (r.message_type, r.your_ip, r.router, dns)
}

#[test]
fn dhcp_lends_addresses_and_keeps_them() {
    let mut s = services();
    let a = [0x02, 0, 0, 0, 0, 0xaa];
    s.input(&dhcp_from(a, DhcpMessageType::Discover, None, "alpha"), NOW);
    let (kind, ip, router, dns) = dhcp_reply(&s.output().unwrap());
    assert_eq!(
        (kind, ip, router),
        (
            DhcpMessageType::Offer,
            Ipv4Addr::new(10, 0, 1, 2),
            Some(Ipv4Addr::new(10, 0, 1, 1))
        )
    );
    assert_eq!(dns, Some(vec![10, 0, 1, 1]));
    s.input(
        &dhcp_from(a, DhcpMessageType::Request, Some(ip), "alpha"),
        NOW,
    );
    assert_eq!(dhcp_reply(&s.output().unwrap()).0, DhcpMessageType::Ack);
    // another machine gets the next address; a request for someone else's is refused
    let b = [0x02, 0, 0, 0, 0, 0xbb];
    s.input(
        &dhcp_from(b, DhcpMessageType::Request, Some(ip), "beta"),
        NOW,
    );
    assert_eq!(dhcp_reply(&s.output().unwrap()).0, DhcpMessageType::Nak);
    s.input(&dhcp_from(b, DhcpMessageType::Discover, None, "beta"), NOW);
    assert_eq!(
        dhcp_reply(&s.output().unwrap()).1,
        Ipv4Addr::new(10, 0, 1, 3)
    );
    assert!(s.take_changed());
    // another tab takes over with the leases: the same address for the same machine
    let leases = decode_leases(&encode_leases(s.leases()));
    assert_eq!(leases, s.leases());
    let mut t = Services::new(
        Config {
            subnet: Ipv4Addr::new(10, 0, 1, 0),
            prefix: 24,
            mac: GW_MAC,
        },
        leases,
        NOW + 1000,
    );
    t.input(
        &dhcp_from(a, DhcpMessageType::Discover, None, "alpha"),
        NOW + 1000,
    );
    assert_eq!(
        dhcp_reply(&t.output().unwrap()).1,
        Ipv4Addr::new(10, 0, 1, 2)
    );
}

#[test]
fn the_gateway_answers_arp_ping_and_dns() {
    let mut s = services();
    let a = [0x02, 0, 0, 0, 0, 0xaa];
    let me = Ipv4Addr::new(10, 0, 1, 2);
    s.input(&dhcp_from(a, DhcpMessageType::Discover, None, "alpha"), NOW);
    s.output();
    // ARP: who has 10.0.1.1?
    let arp = ArpRepr::EthernetIpv4 {
        operation: ArpOperation::Request,
        source_hardware_addr: EthernetAddress(a),
        source_protocol_addr: me,
        target_hardware_addr: EthernetAddress([0; 6]),
        target_protocol_addr: Ipv4Addr::new(10, 0, 1, 1),
    };
    let mut frame = vec![0u8; 14 + arp.buffer_len()];
    let mut e = EthernetFrame::new_unchecked(&mut frame[..]);
    EthernetRepr {
        src_addr: EthernetAddress(a),
        dst_addr: EthernetAddress::BROADCAST,
        ethertype: EthernetProtocol::Arp,
    }
    .emit(&mut e);
    arp.emit(&mut ArpPacket::new_unchecked(e.payload_mut()));
    s.input(&frame, NOW);
    let reply = s.output().expect("an ARP reply");
    let e = EthernetFrame::new_checked(&reply[..]).unwrap();
    let r = ArpRepr::parse(&ArpPacket::new_checked(e.payload()).unwrap()).unwrap();
    assert!(
        matches!(r, ArpRepr::EthernetIpv4 { operation: ArpOperation::Reply, source_hardware_addr, .. } if source_hardware_addr == EthernetAddress(GW_MAC))
    );
    // ping the gateway
    let echo = Icmpv4Repr::EchoRequest {
        ident: 1,
        seq_no: 7,
        data: b"tidemark",
    };
    let ip = Ipv4Repr {
        src_addr: me,
        dst_addr: Ipv4Addr::new(10, 0, 1, 1),
        next_header: IpProtocol::Icmp,
        payload_len: echo.buffer_len(),
        hop_limit: 64,
    };
    let mut frame = vec![0u8; 14 + 20 + echo.buffer_len()];
    let mut e = EthernetFrame::new_unchecked(&mut frame[..]);
    EthernetRepr {
        src_addr: EthernetAddress(a),
        dst_addr: EthernetAddress(GW_MAC),
        ethertype: EthernetProtocol::Ipv4,
    }
    .emit(&mut e);
    let mut p = Ipv4Packet::new_unchecked(e.payload_mut());
    ip.emit(&mut p, &ChecksumCapabilities::default());
    echo.emit(
        &mut Icmpv4Packet::new_unchecked(p.payload_mut()),
        &ChecksumCapabilities::default(),
    );
    s.input(&frame, NOW);
    let reply = s.output().expect("an echo reply");
    let e = EthernetFrame::new_checked(&reply[..]).unwrap();
    let p = Ipv4Packet::new_checked(e.payload()).unwrap();
    let icmp = Icmpv4Repr::parse(
        &Icmpv4Packet::new_checked(p.payload()).unwrap(),
        &ChecksumCapabilities::default(),
    )
    .unwrap();
    assert!(matches!(icmp, Icmpv4Repr::EchoReply { seq_no: 7, .. }));
    // DNS: alpha.tidemark.internal, and a name nobody has
    let ask = |name: &str| {
        let mut q = vec![0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
        for label in name.split('.') {
            q.push(label.len() as u8);
            q.extend_from_slice(label.as_bytes());
        }
        q.extend_from_slice(&[0, 0, 1, 0, 1]);
        udp_frame(a, GW_MAC, me, Ipv4Addr::new(10, 0, 1, 1), (40000, 53), &q)
    };
    let answer = |s: &mut Services| {
        let f = s.output().expect("a DNS answer");
        let e = EthernetFrame::new_checked(&f[..]).unwrap();
        let p = Ipv4Packet::new_checked(e.payload()).unwrap();
        UdpPacket::new_checked(p.payload())
            .unwrap()
            .payload()
            .to_vec()
    };
    s.input(&ask("alpha.tidemark.internal"), NOW);
    let r = answer(&mut s);
    assert_eq!((r[3] & 0x0f, r[7]), (0, 1), "one answer");
    assert_eq!(&r[r.len() - 4..], &[10, 0, 1, 2]);
    s.input(&ask("example.com"), NOW);
    assert_eq!(answer(&mut s)[3] & 0x0f, 3, "NXDOMAIN");
}
