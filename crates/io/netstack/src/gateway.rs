//! A card's way out to the internet, in the tab its machine runs in: the guest's TCP connections and UDP datagrams to
//! addresses outside its network end here and become streams of the relay ([`Action`]), and what comes back on those
//! streams goes to the guest as if from the destination. Nothing about a connection crosses tabs: closing the tab
//! ends its machine's connections only.
//!
//! TCP is terminated by smoltcp (on IP, the card's frames' Ethernet header added here), which accepts a connection to
//! any address (AnyIP): a SYN to an outside address gets a listening socket on that address and port, and a stream
//! is opened to it at once. The relay's streams have no half-close, so a guest that ends its side waits for the
//! destination's end. UDP is carried a datagram at a time. DNS questions to the gateway for names outside the
//! network's own (`<name>`, `<name>.tidemark.internal`) go to a public resolver; the network's services answer the
//! rest. ICMP does not cross (the relay carries TCP and UDP only).
//!
//! The page may also connect to a port of the guest ([`Gateway::connect_guest`], the portal's way to the guest's
//! servers): the gateway connects from its own address, and the connection is a flow as the relay's are, its data
//! and its end going to the page instead. The page exchanges UDP datagrams with a port of the guest the same way
//! ([`Gateway::connect_guest_udp`]), from a port of the gateway's address, a datagram at a time.

use std::collections::VecDeque;
use std::net::Ipv4Addr;

use smoltcp::iface::{Config as IfaceConfig, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::tcp;
use smoltcp::time::Instant;
use smoltcp::wire::{
    ArpPacket, ArpRepr, DhcpMessageType, DhcpPacket, DhcpRepr, EthernetAddress, EthernetFrame,
    EthernetProtocol, EthernetRepr, HardwareAddress, IpAddress, IpCidr, IpListenEndpoint,
    IpProtocol, Ipv4Cidr, Ipv4Packet, Ipv4Repr, TcpPacket, UdpPacket, UdpRepr,
};

use crate::DOMAIN;

/// The resolver outside names are asked of (Cloudflare's).
pub const RESOLVER: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);
const MTU: usize = 1500;
/// The local ports of the connections the page opens to the guest (the dynamic range, as a host's own).
const FIRST_PORT: u16 = 49152;
/// Each TCP connection's buffers, each way.
const TCP_BUFFER: usize = 256 * 1024;
/// A UDP flow nothing passed through for this long is closed.
const UDP_IDLE_MS: u64 = 120_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Tcp,
    Udp,
}

/// What the gateway asks of the relay's streams. `id` names the gateway's flow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Open {
        id: u32,
        kind: Kind,
        host: Ipv4Addr,
        port: u16,
    },
    Send {
        id: u32,
        data: Vec<u8>,
    },
    Close {
        id: u32,
    },
}

/// IP packets waiting to go into smoltcp, and the ones it sent.
#[derive(Default)]
struct Queues {
    rx: VecDeque<Vec<u8>>,
    tx: VecDeque<Vec<u8>>,
}

struct Rx(Vec<u8>);
struct Tx<'a>(&'a mut VecDeque<Vec<u8>>);

impl RxToken for Rx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

impl TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut packet = vec![0u8; len];
        let r = f(&mut packet);
        self.0.push_back(packet);
        r
    }
}

impl Device for Queues {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx<'a>;
    fn receive(&mut self, _: Instant) -> Option<(Rx, Tx<'_>)> {
        let packet = self.rx.pop_front()?;
        Some((Rx(packet), Tx(&mut self.tx)))
    }
    fn transmit(&mut self, _: Instant) -> Option<Tx<'_>> {
        Some(Tx(&mut self.tx))
    }
    fn capabilities(&self) -> DeviceCapabilities {
        let mut c = DeviceCapabilities::default();
        c.medium = Medium::Ip;
        c.max_transmission_unit = MTU;
        c
    }
}

struct TcpFlow {
    id: u32,
    handle: SocketHandle,
    guest: (Ipv4Addr, u16),
    remote: (Ipv4Addr, u16),
    /// what came from the destination and does not fit the socket yet
    to_guest: VecDeque<u8>,
    /// the destination's end: Some(true) the end of its data, Some(false) a failure
    remote_end: Option<bool>,
    /// the guest's side is closed: the stream was asked to close
    closed: bool,
    fin_sent: bool,
    /// the socket is done: removed at the next poll (after its last segment, a FIN or a RST, went out)
    finished: bool,
    /// the page connected to the guest (`remote` is then the gateway's own end)
    inbound: bool,
}

struct UdpFlow {
    id: u32,
    guest_port: u16,
    remote: (Ipv4Addr, u16),
    /// where the guest's datagrams went (the gateway, for DNS): the answers come from there
    shown_as: (Ipv4Addr, u16),
    last_ms: u64,
    /// the page exchanges datagrams with the guest (`remote` is then the gateway's own end): nothing goes to the relay
    inbound: bool,
}

pub struct Gateway {
    subnet: Ipv4Addr,
    prefix: u8,
    gateway: Ipv4Addr,
    gateway_mac: [u8; 6],
    guest_mac: [u8; 6],
    iface: Interface,
    sockets: SocketSet<'static>,
    queues: Queues,
    tcp: Vec<TcpFlow>,
    udp: Vec<UdpFlow>,
    next_id: u32,
    actions: VecDeque<Action>,
    frames: VecDeque<Vec<u8>>,
    /// the guest's address, from what it sent
    guest_ip: Option<Ipv4Addr>,
    /// the next local port for a connection to the guest
    next_port: u16,
}

fn now(ms: u64) -> Instant {
    Instant::from_millis(ms as i64)
}

impl Gateway {
    /// The gateway of a card at `guest_mac` on the network `subnet`/`prefix`, whose gateway has `gateway_mac`.
    pub fn new(
        subnet: Ipv4Addr,
        prefix: u8,
        gateway_mac: [u8; 6],
        guest_mac: [u8; 6],
        now_ms: u64,
    ) -> Gateway {
        let gateway = Ipv4Addr::from(u32::from(subnet) + 1);
        let mut queues = Queues::default();
        let mut iface = Interface::new(
            IfaceConfig::new(HardwareAddress::Ip),
            &mut queues,
            now(now_ms),
        );
        iface.update_ip_addrs(|addrs| {
            let _ = addrs.push(IpCidr::Ipv4(Ipv4Cidr::new(gateway, prefix)));
        });
        // every address through ourselves: with AnyIP, packets to any address are taken
        let _ = iface.routes_mut().add_default_ipv4_route(gateway);
        iface.set_any_ip(true);
        Gateway {
            subnet,
            prefix,
            gateway,
            gateway_mac,
            guest_mac,
            iface,
            sockets: SocketSet::new(Vec::new()),
            queues,
            tcp: Vec::new(),
            udp: Vec::new(),
            next_id: 1,
            actions: VecDeque::new(),
            frames: VecDeque::new(),
            guest_ip: None,
            next_port: FIRST_PORT,
        }
    }

    fn inside(&self, ip: Ipv4Addr) -> bool {
        let mask = if self.prefix == 0 {
            0
        } else {
            u32::MAX << (32 - self.prefix)
        };
        u32::from(ip) & mask == u32::from(self.subnet) & mask
    }

    fn id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    /// A frame the card sent: true if it is the gateway's to carry out (it is then not for the network).
    pub fn take_frame(&mut self, frame: &[u8], now_ms: u64) -> bool {
        let Ok(eth) = EthernetFrame::new_checked(frame) else {
            return false;
        };
        // (a guest that sends nothing out still says its address to the network: the page connects to it there)
        if eth.src_addr() == EthernetAddress(self.guest_mac)
            && let Some(ip) = said_address(&eth)
        {
            self.guest_ip = Some(ip);
        }
        if eth.dst_addr() != EthernetAddress(self.gateway_mac)
            || eth.ethertype() != EthernetProtocol::Ipv4
        {
            return false;
        }
        let Ok(ip) = Ipv4Packet::new_checked(eth.payload()) else {
            return false;
        };
        let (src, dst) = (ip.src_addr(), ip.dst_addr());
        if !src.is_unspecified() {
            self.guest_ip = Some(src);
        }
        if dst == self.gateway {
            // the guest's side of a connection the page opened to it
            if ip.next_header() == IpProtocol::Tcp
                && let Ok(tcp) = TcpPacket::new_checked(ip.payload())
                && self
                    .tcp
                    .iter()
                    .any(|f| f.inbound && f.remote.1 == tcp.dst_port())
            {
                self.queues.rx.push_back(eth.payload().to_vec());
                self.poll(now_ms, |_| usize::MAX);
                return true;
            }
            // a datagram from the port the page exchanges datagrams with, to the gateway's end of that exchange
            if ip.next_header() == IpProtocol::Udp
                && let Ok(udp) = UdpPacket::new_checked(ip.payload())
                && let Some(f) = self.udp.iter_mut().find(|f| {
                    f.inbound && f.remote.1 == udp.dst_port() && f.guest_port == udp.src_port()
                })
            {
                f.last_ms = now_ms;
                let id = f.id;
                self.actions.push_back(Action::Send {
                    id,
                    data: udp.payload().to_vec(),
                });
                return true;
            }
            // DNS for an outside name: to the resolver, answered as if by the gateway
            if ip.next_header() == IpProtocol::Udp
                && let Ok(udp) = UdpPacket::new_checked(ip.payload())
                && udp.dst_port() == 53
                && outside_name(udp.payload())
            {
                let payload = udp.payload().to_vec();
                self.udp_out(
                    udp.src_port(),
                    (RESOLVER, 53),
                    (self.gateway, 53),
                    payload,
                    now_ms,
                );
                return true;
            }
            return false;
        }
        if self.inside(dst) || dst.is_broadcast() || dst.is_multicast() {
            return false;
        }
        match ip.next_header() {
            IpProtocol::Tcp => {
                if let Ok(tcp) = TcpPacket::new_checked(ip.payload())
                    && tcp.syn()
                    && !tcp.ack()
                {
                    self.tcp_connect((src, tcp.src_port()), (dst, tcp.dst_port()));
                }
                self.queues.rx.push_back(eth.payload().to_vec());
                self.poll(now_ms, |_| usize::MAX);
            }
            IpProtocol::Udp => {
                if let Ok(udp) = UdpPacket::new_checked(ip.payload()) {
                    let payload = udp.payload().to_vec();
                    self.udp_out(
                        udp.src_port(),
                        (dst, udp.dst_port()),
                        (dst, udp.dst_port()),
                        payload,
                        now_ms,
                    );
                }
            }
            // (ICMP and the rest do not cross the relay)
            _ => {}
        }
        true
    }

    /// A guest's SYN to a destination it has no connection to: a socket listens there, and a stream opens.
    fn tcp_connect(&mut self, guest: (Ipv4Addr, u16), remote: (Ipv4Addr, u16)) {
        if self
            .tcp
            .iter()
            .any(|f| f.guest == guest && f.remote == remote)
        {
            return;
        }
        let mut socket = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0u8; TCP_BUFFER]),
            tcp::SocketBuffer::new(vec![0u8; TCP_BUFFER]),
        );
        let local = IpListenEndpoint {
            addr: Some(IpAddress::Ipv4(remote.0)),
            port: remote.1,
        };
        if socket.listen(local).is_err() {
            return;
        }
        socket.set_nagle_enabled(false);
        let handle = self.sockets.add(socket);
        let id = self.id();
        self.tcp.push(TcpFlow {
            id,
            handle,
            guest,
            remote,
            to_guest: VecDeque::new(),
            remote_end: None,
            closed: false,
            fin_sent: false,
            finished: false,
            inbound: false,
        });
        self.actions.push_back(Action::Open {
            id,
            kind: Kind::Tcp,
            host: remote.0,
            port: remote.1,
        });
    }

    /// Connect to the guest's TCP `port` from the gateway's address: the flow's id, whose data the guest sends come as
    /// `Action::Send` and its end as `Action::Close`, and which takes `data` and `closed` as a stream's. None: the
    /// guest's address is not known yet (it has sent nothing).
    pub fn connect_guest(&mut self, port: u16, now_ms: u64) -> Option<u32> {
        let guest = self.guest_ip?;
        let mut socket = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0u8; TCP_BUFFER]),
            tcp::SocketBuffer::new(vec![0u8; TCP_BUFFER]),
        );
        socket.set_nagle_enabled(false);
        let local = self.local_port();
        let cx = self.iface.context();
        socket
            .connect(
                cx,
                (IpAddress::Ipv4(guest), port),
                (IpAddress::Ipv4(self.gateway), local),
            )
            .ok()?;
        let handle = self.sockets.add(socket);
        let id = self.id();
        self.tcp.push(TcpFlow {
            id,
            handle,
            guest: (guest, port),
            remote: (self.gateway, local),
            to_guest: VecDeque::new(),
            remote_end: None,
            closed: false,
            fin_sent: false,
            finished: false,
            inbound: true,
        });
        self.poll(now_ms, |_| usize::MAX);
        Some(id)
    }

    /// Exchange UDP datagrams with the guest's `port` from a port of the gateway's address: the flow's id. `data`
    /// sends one datagram to the guest; each datagram the guest sends back from that port comes as an `Action::Send`,
    /// and the flow's end as `Action::Close` (after `UDP_IDLE_MS` with nothing either way). None: the guest's address
    /// is not known yet (it has sent nothing).
    pub fn connect_guest_udp(&mut self, port: u16, now_ms: u64) -> Option<u32> {
        self.guest_ip?;
        let local = self.local_port();
        let id = self.id();
        self.udp.push(UdpFlow {
            id,
            guest_port: port,
            remote: (self.gateway, local),
            shown_as: (self.gateway, local),
            last_ms: now_ms,
            inbound: true,
        });
        Some(id)
    }

    /// The next port of the gateway's address for a flow the page opens to the guest.
    fn local_port(&mut self) -> u16 {
        let local = self.next_port;
        self.next_port = if local == u16::MAX {
            FIRST_PORT
        } else {
            local + 1
        };
        local
    }

    fn udp_out(
        &mut self,
        guest_port: u16,
        remote: (Ipv4Addr, u16),
        shown_as: (Ipv4Addr, u16),
        data: Vec<u8>,
        now_ms: u64,
    ) {
        let id = match self
            .udp
            .iter_mut()
            .find(|f| f.guest_port == guest_port && f.remote == remote)
        {
            Some(f) => {
                f.last_ms = now_ms;
                f.id
            }
            None => {
                let id = self.id();
                self.udp.push(UdpFlow {
                    id,
                    guest_port,
                    remote,
                    shown_as,
                    last_ms: now_ms,
                    inbound: false,
                });
                self.actions.push_back(Action::Open {
                    id,
                    kind: Kind::Udp,
                    host: remote.0,
                    port: remote.1,
                });
                id
            }
        };
        self.actions.push_back(Action::Send { id, data });
    }

    /// Bytes the destination of flow `id` sent.
    pub fn data(&mut self, id: u32, data: &[u8], now_ms: u64) {
        if let Some(f) = self.tcp.iter_mut().find(|f| f.id == id) {
            f.to_guest.extend(data);
            return;
        }
        let Some(f) = self.udp.iter_mut().find(|f| f.id == id) else {
            return;
        };
        f.last_ms = now_ms;
        let (from, guest_port) = (f.shown_as, f.guest_port);
        if let Some(guest) = self.guest_ip {
            let packet = udp_packet(from, (guest, guest_port), data);
            self.frames.push_back(self.ethernet(&packet));
        }
    }

    /// The stream of flow `id` closed: `voluntary`, the destination's end of data; otherwise a failure.
    pub fn closed(&mut self, id: u32, voluntary: bool) {
        if let Some(f) = self.tcp.iter_mut().find(|f| f.id == id) {
            f.remote_end = Some(voluntary);
            return;
        }
        self.udp.retain(|f| f.id != id);
    }

    /// Every stream is gone (the relay's connection ended): every connection through the relay is reset. The page's
    /// own connections and exchanges with the guest never went through it, and go on.
    pub fn reset(&mut self) {
        for f in self.tcp.iter_mut().filter(|f| !f.inbound) {
            f.remote_end = Some(false);
        }
        self.udp.retain(|f| f.inbound);
    }

    fn ethernet(&self, packet: &[u8]) -> Vec<u8> {
        let repr = EthernetRepr {
            src_addr: EthernetAddress(self.gateway_mac),
            dst_addr: EthernetAddress(self.guest_mac),
            ethertype: EthernetProtocol::Ipv4,
        };
        let mut frame = vec![0u8; repr.buffer_len() + packet.len()];
        let mut eth = EthernetFrame::new_unchecked(&mut frame);
        repr.emit(&mut eth);
        eth.payload_mut().copy_from_slice(packet);
        frame
    }

    /// Move data between the sockets and the streams, and let smoltcp send what is due. `room(id)`: how much the
    /// stream of flow `id` may take now (the guest's data waits in its socket otherwise, so a slow destination slows
    /// the guest).
    pub fn poll(&mut self, now_ms: u64, room: impl Fn(u32) -> usize) {
        let t = now(now_ms);
        self.iface.poll(t, &mut self.queues, &mut self.sockets);
        let mut buf = vec![0u8; 64 * 1024];
        let mut gone = Vec::new();
        for f in &mut self.tcp {
            if f.finished {
                gone.push(f.handle);
                continue;
            }
            let socket = self.sockets.get_mut::<tcp::Socket>(f.handle);
            // the destination's data, as the socket takes it
            while !f.to_guest.is_empty() && socket.can_send() {
                let (a, _) = f.to_guest.as_slices();
                match socket.send_slice(a) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => drop(f.to_guest.drain(..n)),
                }
            }
            // the guest's data, as the stream has room
            let mut allowed = room(f.id);
            while allowed > 0 && socket.can_recv() {
                let want = allowed.min(buf.len());
                match socket.recv_slice(&mut buf[..want]) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        allowed -= n.min(allowed);
                        self.actions.push_back(Action::Send {
                            id: f.id,
                            data: buf[..n].to_vec(),
                        });
                    }
                }
            }
            // (the page hears the guest's end of its data once it has read the rest: an answer that ends with the
            // connection, as HTTP's `Connection: close`, is whole then)
            if f.inbound
                && !f.closed
                && !socket.may_recv()
                && !socket.can_recv()
                && socket.state() != tcp::State::SynSent
            {
                f.closed = true;
                self.actions.push_back(Action::Close { id: f.id });
            }
            match f.remote_end {
                Some(false) => socket.abort(),
                Some(true) if f.to_guest.is_empty() && !f.fin_sent => {
                    socket.close();
                    f.fin_sent = true;
                }
                _ => {}
            }
            let state = socket.state();
            let guest_gone = matches!(state, tcp::State::Closed | tcp::State::TimeWait);
            if guest_gone && !f.closed {
                f.closed = true;
                if f.remote_end.is_none() {
                    self.actions.push_back(Action::Close { id: f.id });
                }
            }
            f.finished = guest_gone;
        }
        if !gone.is_empty() {
            self.tcp.retain(|f| !gone.contains(&f.handle));
            for h in gone {
                self.sockets.remove(h);
            }
        }
        let idle: Vec<u32> = self
            .udp
            .iter()
            .filter(|f| now_ms.saturating_sub(f.last_ms) > UDP_IDLE_MS)
            .map(|f| f.id)
            .collect();
        for id in idle {
            self.udp.retain(|f| f.id != id);
            self.actions.push_back(Action::Close { id });
        }
        self.iface.poll(t, &mut self.queues, &mut self.sockets);
        while let Some(packet) = self.queues.tx.pop_front() {
            let frame = self.ethernet(&packet);
            self.frames.push_back(frame);
        }
    }

    pub fn next_action(&mut self) -> Option<Action> {
        self.actions.pop_front()
    }

    /// The next frame for the card.
    pub fn next_frame(&mut self) -> Option<Vec<u8>> {
        self.frames.pop_front()
    }
}

/// An IPv4 UDP packet from `from` to `to`.
fn udp_packet(from: (Ipv4Addr, u16), to: (Ipv4Addr, u16), data: &[u8]) -> Vec<u8> {
    let udp = UdpRepr {
        src_port: from.1,
        dst_port: to.1,
    };
    let ip = Ipv4Repr {
        src_addr: from.0,
        dst_addr: to.0,
        next_header: IpProtocol::Udp,
        payload_len: udp.header_len() + data.len(),
        hop_limit: 64,
    };
    let mut packet = vec![0u8; ip.buffer_len() + ip.payload_len];
    let checksums = smoltcp::phy::ChecksumCapabilities::default();
    let mut p = Ipv4Packet::new_unchecked(&mut packet);
    ip.emit(&mut p, &checksums);
    let mut u = UdpPacket::new_unchecked(p.payload_mut());
    udp.emit(
        &mut u,
        &ip.src_addr.into(),
        &ip.dst_addr.into(),
        data.len(),
        |b| b.copy_from_slice(data),
        &checksums,
    );
    packet
}

/// The address a frame of the guest's says is its own: an ARP packet's sender, or the address a DHCP request asks
/// for (or renews).
fn said_address(eth: &EthernetFrame<&[u8]>) -> Option<Ipv4Addr> {
    let ip = match eth.ethertype() {
        EthernetProtocol::Arp => {
            match ArpRepr::parse(&ArpPacket::new_checked(eth.payload()).ok()?).ok()? {
                ArpRepr::EthernetIpv4 {
                    source_protocol_addr,
                    ..
                } => source_protocol_addr,
                _ => return None,
            }
        }
        EthernetProtocol::Ipv4 => {
            let ip = Ipv4Packet::new_checked(eth.payload()).ok()?;
            if ip.next_header() != IpProtocol::Udp {
                return None;
            }
            let udp = UdpPacket::new_checked(ip.payload()).ok()?;
            if udp.dst_port() != 67 {
                return None;
            }
            let packet = DhcpPacket::new_checked(udp.payload()).ok()?;
            let dhcp = DhcpRepr::parse(&packet).ok()?;
            if dhcp.message_type != DhcpMessageType::Request {
                return None;
            }
            dhcp.requested_ip
                .filter(|a| !a.is_unspecified())
                .unwrap_or(dhcp.client_ip)
        }
        _ => return None,
    };
    (!ip.is_unspecified()).then_some(ip)
}

/// The name a DNS question asks about, if it is outside the network's own names (those have no dot, or end with the
/// network's domain).
fn outside_name(query: &[u8]) -> bool {
    let Some(mut i) = (query.len() > 12).then_some(12usize) else {
        return false;
    };
    let mut labels = Vec::new();
    while let Some(&len) = query.get(i) {
        if len == 0 {
            break;
        }
        if len & 0xc0 != 0 {
            return false;
        }
        let Some(label) = query.get(i + 1..i + 1 + len as usize) else {
            return false;
        };
        labels.push(String::from_utf8_lossy(label).to_ascii_lowercase());
        i += 1 + len as usize;
    }
    let name = labels.join(".");
    labels.len() > 1 && name != DOMAIN && !name.ends_with(&format!(".{DOMAIN}"))
}

#[cfg(test)]
mod tests;
