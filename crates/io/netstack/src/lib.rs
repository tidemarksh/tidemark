//! The services of a virtual network: what Tidemark answers on a network whose services are
//! on. One tab per network runs them; frames come from and go to the network's switch.
//!
//! - The gateway: the subnet's first address, with a locally administered MAC address made from the network. ARP and
//!   ping are answered by smoltcp (0BSD). A network that goes out to the internet has a [`gateway::Gateway`] per
//!   card, which carries the guests' TCP and UDP to the relay.
//! - DHCP (written here with smoltcp's DHCP types): the other addresses of the subnet, the same one for the same MAC
//!   address, for a day; with the subnet, the gateway as router and DNS server, the domain, and the name the guest
//!   sent remembered.
//! - DNS (UDP 53): the names of the machines that got an address here, as `<name>` and `<name>.<domain>`, and the
//!   gateway as `gateway`. Other names do not exist (NXDOMAIN), unless the network goes out to the internet: then a
//!   card's gateway (`gateway`, in its machine's tab) takes the questions for them to a resolver first.
//!
//! The leases are kept outside too ([`encode_leases`], [`decode_leases`]): the tabs pass them around, so that another
//! tab taking over the services gives the same addresses.

pub mod gateway;

use std::collections::VecDeque;
use std::net::Ipv4Addr;

use smoltcp::iface::{Config as IfaceConfig, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::udp;
use smoltcp::time::Instant;
use smoltcp::wire::{
    DhcpMessageType, DhcpOption, DhcpPacket, DhcpRepr, EthernetAddress, EthernetFrame,
    EthernetProtocol, EthernetRepr, HardwareAddress, IpCidr, IpProtocol, Ipv4Cidr, Ipv4Packet,
    Ipv4Repr, UdpPacket, UdpRepr,
};

/// The domain the machines' names are under.
pub const DOMAIN: &str = "tidemark.internal";
/// How long an address is lent, in seconds.
const LEASE_SECONDS: u32 = 86_400;
const MTU: usize = 1514;

/// What a network's services serve.
#[derive(Clone, Debug)]
pub struct Config {
    /// the subnet's network address and prefix length
    pub subnet: Ipv4Addr,
    pub prefix: u8,
    /// the gateway's MAC address
    pub mac: [u8; 6],
}

/// An address lent to a machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lease {
    pub mac: [u8; 6],
    pub ip: Ipv4Addr,
    /// the name the guest sent (empty: none)
    pub name: String,
    /// when it runs out, in ms since 1970
    pub expires_ms: u64,
}

/// The gateway's MAC address on the network `base`/`prefix`: locally administered, unicast, the same in every tab and
/// for every network of that subnet (what a guest sees of a network is its subnet, its gateway's address and this:
/// a machine resumed on another network of its subnet finds its gateway as it was).
pub fn gateway_mac(base: u32, prefix: u8) -> [u8; 6] {
    let h = base
        .to_be_bytes()
        .into_iter()
        .chain([prefix])
        .fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
            (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3)
        });
    let b = h.to_be_bytes();
    [0x02, b[1], b[2], b[3], b[4], b[5]]
}

/// Frames waiting to go into smoltcp, and the frames it sent.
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
        let mut frame = vec![0u8; len];
        let r = f(&mut frame);
        self.0.push_back(frame);
        r
    }
}

impl Device for Queues {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx<'a>;
    fn receive(&mut self, _: Instant) -> Option<(Rx, Tx<'_>)> {
        let frame = self.rx.pop_front()?;
        Some((Rx(frame), Tx(&mut self.tx)))
    }
    fn transmit(&mut self, _: Instant) -> Option<Tx<'_>> {
        Some(Tx(&mut self.tx))
    }
    fn capabilities(&self) -> DeviceCapabilities {
        let mut c = DeviceCapabilities::default();
        c.medium = Medium::Ethernet;
        c.max_transmission_unit = MTU;
        c
    }
}

pub struct Services {
    config: Config,
    gateway: Ipv4Addr,
    iface: Interface,
    sockets: SocketSet<'static>,
    dns: SocketHandle,
    queues: Queues,
    leases: Vec<Lease>,
    changed: bool,
}

impl Services {
    /// The services of a network, with the leases known so far, at `now_ms` (ms since 1970).
    pub fn new(config: Config, leases: Vec<Lease>, now_ms: u64) -> Services {
        let base = u32::from(config.subnet);
        let gateway = Ipv4Addr::from(base + 1);
        let mut queues = Queues::default();
        let hw = HardwareAddress::Ethernet(EthernetAddress(config.mac));
        let mut iface = Interface::new(
            IfaceConfig::new(hw),
            &mut queues,
            Instant::from_millis(now_ms as i64),
        );
        iface.update_ip_addrs(|addrs| {
            let _ = addrs.push(IpCidr::Ipv4(Ipv4Cidr::new(gateway, config.prefix)));
        });
        let mut sockets = SocketSet::new(Vec::new());
        let buffer =
            || udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 16], vec![0u8; 8192]);
        let mut dns = udp::Socket::new(buffer(), buffer());
        dns.bind(53).expect("a new socket binds");
        let dns = sockets.add(dns);
        Services {
            config,
            gateway,
            iface,
            sockets,
            dns,
            queues,
            leases,
            changed: false,
        }
    }

    pub fn gateway(&self) -> Ipv4Addr {
        self.gateway
    }

    /// A frame seen on the network. Only what is for the gateway (or for everyone) is looked at.
    pub fn input(&mut self, frame: &[u8], now_ms: u64) {
        let Ok(eth) = EthernetFrame::new_checked(frame) else {
            return;
        };
        let dst = eth.dst_addr();
        if dst != EthernetAddress(self.config.mac) && !dst.is_broadcast() && !dst.is_multicast() {
            return;
        }
        if self.dhcp(frame, now_ms) {
            return;
        }
        self.queues.rx.push_back(frame.to_vec());
        self.poll(now_ms);
    }

    /// Let smoltcp answer (ARP, ping) and answer DNS questions.
    pub fn poll(&mut self, now_ms: u64) {
        let now = Instant::from_millis(now_ms as i64);
        self.iface.poll(now, &mut self.queues, &mut self.sockets);
        let mut answers = Vec::new();
        {
            let socket = self.sockets.get_mut::<udp::Socket>(self.dns);
            while let Ok((query, meta)) = socket.recv() {
                if let Some(answer) = dns_answer(query, &self.leases, self.gateway, now_ms) {
                    answers.push((answer, meta.endpoint));
                }
            }
            for (answer, to) in answers {
                let _ = socket.send_slice(&answer, to);
            }
        }
        self.iface.poll(now, &mut self.queues, &mut self.sockets);
    }

    /// The next frame the services send.
    pub fn output(&mut self) -> Option<Vec<u8>> {
        self.queues.tx.pop_front()
    }

    pub fn leases(&self) -> &[Lease] {
        &self.leases
    }

    /// The leases changed since this was last asked.
    pub fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    /// A DHCP request (UDP to port 67) is answered here. False: the frame is not one.
    fn dhcp(&mut self, frame: &[u8], now_ms: u64) -> bool {
        let Ok(eth) = EthernetFrame::new_checked(frame) else {
            return false;
        };
        if eth.ethertype() != EthernetProtocol::Ipv4 {
            return false;
        }
        let Ok(ip) = Ipv4Packet::new_checked(eth.payload()) else {
            return false;
        };
        if ip.next_header() != IpProtocol::Udp {
            return false;
        }
        let Ok(udp) = UdpPacket::new_checked(ip.payload()) else {
            return false;
        };
        if udp.dst_port() != 67 {
            return false;
        }
        let Ok(packet) = DhcpPacket::new_checked(udp.payload()) else {
            return true;
        };
        let Ok(request) = DhcpRepr::parse(&packet) else {
            return true;
        };
        let name: String = packet
            .options()
            .find(|o| o.kind == 12)
            .map(|o| {
                String::from_utf8_lossy(o.data)
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                    .collect()
            })
            .unwrap_or_default();
        let mac = request.client_hardware_address.0;
        let reply = match request.message_type {
            DhcpMessageType::Discover => self
                .lend(mac, &name, now_ms)
                .map(|ip| (DhcpMessageType::Offer, ip)),
            DhcpMessageType::Request => {
                let asked = request.requested_ip.unwrap_or(request.client_ip);
                // (a request for another server's offer is not ours to answer)
                if request.server_identifier.is_some_and(|s| s != self.gateway) {
                    return true;
                }
                match self.lend(mac, &name, now_ms) {
                    Some(ip) if ip == asked || asked.is_unspecified() => {
                        Some((DhcpMessageType::Ack, ip))
                    }
                    _ => Some((DhcpMessageType::Nak, Ipv4Addr::UNSPECIFIED)),
                }
            }
            DhcpMessageType::Inform => Some((DhcpMessageType::Ack, Ipv4Addr::UNSPECIFIED)),
            _ => None,
        };
        if let Some((kind, ip)) = reply {
            self.reply(&request, kind, ip);
        }
        true
    }

    /// The address lent to `mac` (renewed, with the name it sent), or a free one. None: the subnet is full.
    fn lend(&mut self, mac: [u8; 6], name: &str, now_ms: u64) -> Option<Ipv4Addr> {
        let expires_ms = now_ms + LEASE_SECONDS as u64 * 1000;
        if let Some(l) = self.leases.iter_mut().find(|l| l.mac == mac) {
            if !name.is_empty() && l.name != name {
                l.name = name.to_string();
                self.changed = true;
            }
            if l.expires_ms < expires_ms - 3_600_000 {
                self.changed = true;
            }
            l.expires_ms = expires_ms;
            return Some(l.ip);
        }
        let base = u32::from(self.config.subnet);
        let hosts = (1u64 << (32 - self.config.prefix)) - 2;
        // (from the address after the gateway; an expired lease's address is taken last)
        let taken = |ip: Ipv4Addr, leases: &[Lease]| {
            leases.iter().any(|l| l.ip == ip && l.expires_ms > now_ms)
        };
        let ip = (2..=hosts as u32)
            .map(|k| Ipv4Addr::from(base + k))
            .find(|&ip| !taken(ip, &self.leases))?;
        self.leases.retain(|l| l.ip != ip);
        self.leases.push(Lease {
            mac,
            ip,
            name: name.to_string(),
            expires_ms,
        });
        self.changed = true;
        Some(ip)
    }

    fn reply(&mut self, request: &DhcpRepr<'_>, kind: DhcpMessageType, ip: Ipv4Addr) {
        let mask = Ipv4Addr::from(if self.config.prefix == 0 {
            0
        } else {
            u32::MAX << (32 - self.config.prefix)
        });
        let gw = self.gateway.octets();
        let domain = DOMAIN.as_bytes();
        let options = [
            DhcpOption { kind: 6, data: &gw },
            DhcpOption {
                kind: 15,
                data: domain,
            },
        ];
        let full = kind != DhcpMessageType::Nak;
        let repr = DhcpRepr {
            message_type: kind,
            transaction_id: request.transaction_id,
            secs: 0,
            client_hardware_address: request.client_hardware_address,
            client_ip: if kind == DhcpMessageType::Ack {
                request.client_ip
            } else {
                Ipv4Addr::UNSPECIFIED
            },
            your_ip: ip,
            server_ip: Ipv4Addr::UNSPECIFIED,
            router: full.then_some(self.gateway),
            subnet_mask: full.then_some(mask),
            relay_agent_ip: Ipv4Addr::UNSPECIFIED,
            broadcast: true,
            requested_ip: None,
            client_identifier: None,
            server_identifier: Some(self.gateway),
            parameter_request_list: None,
            dns_servers: None,
            max_size: None,
            lease_duration: (full && !ip.is_unspecified()).then_some(LEASE_SECONDS),
            renew_duration: None,
            rebind_duration: None,
            additional_options: if full { &options } else { &[] },
        };
        let mut payload = vec![0u8; repr.buffer_len()];
        if repr
            .emit(&mut DhcpPacket::new_unchecked(&mut payload[..]))
            .is_err()
        {
            return;
        }
        // (to everyone: the client has no address yet)
        let udp = UdpRepr {
            src_port: 67,
            dst_port: 68,
        };
        let ip_repr = Ipv4Repr {
            src_addr: self.gateway,
            dst_addr: Ipv4Addr::BROADCAST,
            next_header: IpProtocol::Udp,
            payload_len: udp.header_len() + payload.len(),
            hop_limit: 64,
        };
        let eth = EthernetRepr {
            src_addr: EthernetAddress(self.config.mac),
            dst_addr: EthernetAddress::BROADCAST,
            ethertype: EthernetProtocol::Ipv4,
        };
        let mut frame = vec![0u8; eth.buffer_len() + ip_repr.buffer_len() + ip_repr.payload_len];
        let mut e = EthernetFrame::new_unchecked(&mut frame[..]);
        eth.emit(&mut e);
        let mut p = Ipv4Packet::new_unchecked(e.payload_mut());
        ip_repr.emit(&mut p, &smoltcp::phy::ChecksumCapabilities::default());
        let mut u = UdpPacket::new_unchecked(p.payload_mut());
        udp.emit(
            &mut u,
            &self.gateway.into(),
            &Ipv4Addr::BROADCAST.into(),
            payload.len(),
            |b| b.copy_from_slice(&payload),
            &smoltcp::phy::ChecksumCapabilities::default(),
        );
        self.queues.tx.push_back(frame);
    }
}

/// The answer to a DNS question about the network's names (A records), or None for what is not a question.
fn dns_answer(query: &[u8], leases: &[Lease], gateway: Ipv4Addr, now_ms: u64) -> Option<Vec<u8>> {
    if query.len() < 12 || query[2] & 0x80 != 0 || u16::from_be_bytes([query[4], query[5]]) != 1 {
        return None;
    }
    // the question: labels, then type and class
    let mut at = 12;
    let mut labels: Vec<String> = Vec::new();
    loop {
        let len = *query.get(at)? as usize;
        at += 1;
        if len == 0 {
            break;
        }
        if len > 63 {
            return None;
        }
        labels.push(String::from_utf8_lossy(query.get(at..at + len)?).to_ascii_lowercase());
        at += len;
    }
    let qtype = u16::from_be_bytes([*query.get(at)?, *query.get(at + 1)?]);
    let question_end = at + 4;
    query.get(..question_end)?;
    let name = labels.join(".");
    let host = name.strip_suffix(&format!(".{DOMAIN}")).unwrap_or(&name);
    let found = if host == "gateway" {
        Some(gateway)
    } else if host.contains('.') || host.is_empty() {
        None
    } else {
        leases
            .iter()
            .find(|l| l.expires_ms > now_ms && l.name.eq_ignore_ascii_case(host))
            .map(|l| l.ip)
    };
    let mut out = query[..question_end].to_vec();
    // a response, authoritative, recursion desired copied, no recursion available
    out[2] = 0x84 | (query[2] & 0x01);
    out[3] = if found.is_some() { 0 } else { 3 };
    out[6..12].copy_from_slice(&[0, 0, 0, 0, 0, 0]);
    if let (Some(ip), 1) = (found, qtype) {
        out[7] = 1;
        out.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
        out.extend_from_slice(&ip.octets());
    }
    Some(out)
}

/// The leases as bytes (to pass between tabs): for each, the MAC (6), the address (4), the expiry (8, little-endian
/// ms), the name's length (1) and the name.
pub fn encode_leases(leases: &[Lease]) -> Vec<u8> {
    let mut out = Vec::new();
    for l in leases {
        out.extend_from_slice(&l.mac);
        out.extend_from_slice(&l.ip.octets());
        out.extend_from_slice(&l.expires_ms.to_le_bytes());
        let name = &l.name.as_bytes()[..l.name.len().min(255)];
        out.push(name.len() as u8);
        out.extend_from_slice(name);
    }
    out
}

pub fn decode_leases(mut b: &[u8]) -> Vec<Lease> {
    let mut out = Vec::new();
    while b.len() >= 19 {
        let n = b[18] as usize;
        if b.len() < 19 + n {
            break;
        }
        out.push(Lease {
            mac: b[0..6].try_into().unwrap(),
            ip: Ipv4Addr::new(b[6], b[7], b[8], b[9]),
            expires_ms: u64::from_le_bytes(b[10..18].try_into().unwrap()),
            name: String::from_utf8_lossy(&b[19..19 + n]).into_owned(),
        });
        b = &b[19 + n..];
    }
    out
}

#[cfg(test)]
mod tests;
