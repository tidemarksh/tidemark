//! A virtio serial device with named ports (virtio 1.2, 5.3, with `VIRTIO_CONSOLE_F_MULTIPORT`), as QEMU's
//! `virtio-serial-pci` with one `virtserialport`: the guest finds the port as `/dev/virtio-ports/<name>`. Its one port
//! is `org.qemu.guest_agent.0`, which the QEMU guest agent (qemu-ga) of a distribution opens by itself; the page
//! speaks the agent's protocol over it (commands run, files read and written).
//!
//! The port is number 1, as QEMU numbers a `virtserialport` (port 0 is a console's): queues 0 and 1 are port 0's,
//! unused; 2 and 3 the control queues; 4 and 5 port 1's receive and transmit queues.

use std::collections::VecDeque;

use super::{Event, Transport};
use crate::Msi;
use tm_memory::PhysMem;

const F_MULTIPORT: u64 = 1 << 1;
const PORTS: u32 = 2;
const CONTROL_RX: usize = 2;
const CONTROL_TX: usize = 3;
const PORT: u32 = 1;
const PORT_RX: usize = 4;
const PORT_TX: usize = 5;
/// The port's name, which qemu-ga's service waits for.
pub const AGENT_PORT: &str = "org.qemu.guest_agent.0";
/// The most the page sends that the guest has not taken.
const WAITING: usize = 1 << 20;

// control events (`struct virtio_console_control`: id, event, value)
const DEVICE_READY: u16 = 0;
const PORT_ADD: u16 = 1;
const PORT_READY: u16 = 3;
const PORT_OPEN: u16 = 6;
const PORT_NAME: u16 = 7;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct VirtioSerial {
    t: Transport,
    /// control messages for the guest, not yet in its buffers
    control: VecDeque<Vec<u8>>,
    /// what the page sent the port and the guest has not taken
    input: VecDeque<u8>,
    /// the guest has the port open
    pub open: bool,
    /// what the guest wrote to the port, for the page
    #[serde(skip)]
    pub out: Vec<u8>,
}

fn control(id: u32, event: u16, value: u16, data: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(8 + data.len());
    m.extend_from_slice(&id.to_le_bytes());
    m.extend_from_slice(&event.to_le_bytes());
    m.extend_from_slice(&value.to_le_bytes());
    m.extend_from_slice(data);
    m
}

impl VirtioSerial {
    /// The device whose BAR is at `bar` until the guest moves it.
    pub fn new(bar: u64) -> VirtioSerial {
        VirtioSerial {
            // device type 3 (console), simple communication controller ("other"); six queues, a vector each and one
            // for the configuration
            t: Transport::new(3, 0x07, 0x80, bar, F_MULTIPORT, 2 * PORTS as usize + 2, 7),
            control: VecDeque::new(),
            input: VecDeque::new(),
            open: false,
            out: Vec::new(),
        }
    }

    pub fn cfg_read(&self, reg: u32) -> u32 {
        self.t.cfg_read(reg)
    }
    pub fn cfg_write(&mut self, reg: u32, size: u32, v: u32) {
        self.t.cfg_write(reg, size, v)
    }
    /// The INTA pin's level (see `Transport::intx`).
    pub fn intx(&self) -> bool {
        self.t.intx()
    }
    /// The queues as they stand (see `Transport::describe`).
    pub fn describe(&self, mem: &PhysMem) -> String {
        self.t.describe(mem)
    }

    /// The configuration: cols, rows (unused), max_nr_ports, emerg_wr.
    fn devcfg(&self) -> [u8; 12] {
        let mut c = [0u8; 12];
        c[4..8].copy_from_slice(&PORTS.to_le_bytes());
        c
    }

    pub fn mmio_read(&mut self, pa: u64, size: u32) -> Option<u64> {
        let c = self.devcfg();
        self.t.mmio_read(pa, size, &c)
    }

    /// True if the access was the device's.
    pub fn mmio_write(
        &mut self,
        pa: u64,
        size: u32,
        v: u64,
        mem: &PhysMem,
        lapic: &mut dyn Msi,
    ) -> bool {
        if self.t.devcfg_offset(pa).is_some() {
            return true;
        }
        match self.t.mmio_write(pa, size, v) {
            None => false,
            Some(Event::Notify(q)) => {
                match q as usize {
                    CONTROL_TX => self.take_control(mem, lapic),
                    PORT_TX => self.take_port(mem, lapic),
                    _ => {}
                }
                // (new receive buffers, or answers to send)
                self.deliver(mem, lapic);
                true
            }
            Some(Event::Reset) => {
                self.control.clear();
                self.input.clear();
                self.open = false;
                true
            }
            Some(Event::None) => true,
        }
    }

    /// How many bytes for the port it takes now (what waits for the guest is bounded: the page holds the rest back).
    pub fn room(&self) -> usize {
        WAITING.saturating_sub(self.input.len())
    }

    /// Bytes for the port, from the page: at most `room()` of them are taken; how many.
    pub fn send(&mut self, bytes: &[u8], mem: &PhysMem, lapic: &mut dyn Msi) -> usize {
        let n = bytes.len().min(self.room());
        self.input.extend(&bytes[..n]);
        self.deliver(mem, lapic);
        n
    }

    /// The driver's control messages: it is ready (the port is offered), the port is ready (it gets its name, and is
    /// open on the host's side), the guest opened or closed it.
    fn take_control(&mut self, mem: &PhysMem, lapic: &mut dyn Msi) {
        let mut any = false;
        while let Some(head) = self.t.pop(mem, CONTROL_TX) {
            let mut m = Vec::new();
            for (addr, len, write) in self.t.chain(mem, CONTROL_TX, head) {
                if write {
                    continue;
                }
                let mut b = vec![0u8; len as usize];
                if mem.read(addr, &mut b).is_ok() {
                    m.extend_from_slice(&b);
                }
            }
            self.t.push_used(mem, CONTROL_TX, head, 0);
            any = true;
            if m.len() < 8 {
                continue;
            }
            let id = u32::from_le_bytes(m[0..4].try_into().unwrap());
            let event = u16::from_le_bytes(m[4..6].try_into().unwrap());
            let value = u16::from_le_bytes(m[6..8].try_into().unwrap());
            match event {
                DEVICE_READY if value == 1 => {
                    self.control.push_back(control(PORT, PORT_ADD, 0, &[]))
                }
                PORT_READY if id == PORT && value == 1 => {
                    self.control
                        .push_back(control(PORT, PORT_NAME, 1, AGENT_PORT.as_bytes()));
                    self.control.push_back(control(PORT, PORT_OPEN, 1, &[]));
                }
                PORT_OPEN if id == PORT => self.open = value == 1,
                _ => {}
            }
        }
        if any && self.t.wants_interrupt(mem, CONTROL_TX) {
            self.t.interrupt(CONTROL_TX, lapic);
        }
    }

    /// What the guest wrote to the port.
    fn take_port(&mut self, mem: &PhysMem, lapic: &mut dyn Msi) {
        let mut any = false;
        while let Some(head) = self.t.pop(mem, PORT_TX) {
            for (addr, len, write) in self.t.chain(mem, PORT_TX, head) {
                if write {
                    continue;
                }
                let mut b = vec![0u8; len as usize];
                if mem.read(addr, &mut b).is_ok() {
                    self.out.extend_from_slice(&b);
                }
            }
            self.t.push_used(mem, PORT_TX, head, 0);
            any = true;
        }
        if any && self.t.wants_interrupt(mem, PORT_TX) {
            self.t.interrupt(PORT_TX, lapic);
        }
    }

    /// Fill the guest's receive buffers: the control messages, then the port's bytes.
    fn deliver(&mut self, mem: &PhysMem, lapic: &mut dyn Msi) {
        let mut any = false;
        while let Some(m) = self.control.front() {
            let Some(head) = self.t.pop(mem, CONTROL_RX) else {
                break;
            };
            let mut written = 0usize;
            for (addr, len, write) in self.t.chain(mem, CONTROL_RX, head) {
                if !write || written == m.len() {
                    continue;
                }
                let n = (len as usize).min(m.len() - written);
                let _ = mem.write(addr, &m[written..written + n]);
                written += n;
            }
            self.t.push_used(mem, CONTROL_RX, head, written as u32);
            self.control.pop_front();
            any = true;
        }
        if any && self.t.wants_interrupt(mem, CONTROL_RX) {
            self.t.interrupt(CONTROL_RX, lapic);
        }
        let mut any = false;
        while !self.input.is_empty() {
            let Some(head) = self.t.pop(mem, PORT_RX) else {
                break;
            };
            let mut written = 0u32;
            for (addr, len, write) in self.t.chain(mem, PORT_RX, head) {
                if !write {
                    continue;
                }
                let n = (len as usize).min(self.input.len());
                let bytes: Vec<u8> = self.input.drain(..n).collect();
                let _ = mem.write(addr, &bytes);
                written += n as u32;
                if self.input.is_empty() {
                    break;
                }
            }
            self.t.push_used(mem, PORT_RX, head, written);
            any = true;
        }
        if any && self.t.wants_interrupt(mem, PORT_RX) {
            self.t.interrupt(PORT_RX, lapic);
        }
    }

    /// Take a saved state (Suspend), keeping what waits to go to the page.
    pub fn restore(&mut self, mut saved: VirtioSerial) {
        saved.out = std::mem::take(&mut self.out);
        *self = saved;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Msis(Vec<u32>);
    impl Msi for Msis {
        fn msi(&mut self, _: u32, data: u32) {
            self.0.push(data);
        }
    }

    const BAR: u64 = 0xc000_0000;
    /// queue `q`'s rings: descriptors at the base, available ring at +0x1000, used ring at +0x2000
    fn ring(q: u64) -> u64 {
        0x1_0000 + q * 0x1_0000
    }

    fn descriptor(mem: &PhysMem, q: u64, k: u16, addr: u64, len: u32, flags: u16) {
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&addr.to_le_bytes());
        b[8..12].copy_from_slice(&len.to_le_bytes());
        b[12..14].copy_from_slice(&flags.to_le_bytes());
        mem.write(ring(q) + 16 * k as u64, &b).unwrap();
    }

    fn avail(mem: &PhysMem, q: u64, idx: u16, head: u16) {
        let base = ring(q);
        mem.write(base + 0x1004 + 2 * (idx as u64 % 8), &head.to_le_bytes())
            .unwrap();
        mem.write(base + 0x1002, &(idx + 1).to_le_bytes()).unwrap();
    }

    fn used(mem: &PhysMem, q: u64) -> u16 {
        let mut b = [0u8; 2];
        mem.read(ring(q) + 0x2002, &mut b).unwrap();
        u16::from_le_bytes(b)
    }

    fn notify(s: &mut VirtioSerial, q: u64, mem: &PhysMem, msis: &mut Msis) {
        assert!(s.mmio_write(BAR + 0x3000 + 4 * q, 2, q, mem, msis));
    }

    /// A driver as Linux's: MULTIPORT, six queues.
    fn set_up(mem: &PhysMem, msis: &mut Msis) -> VirtioSerial {
        let mut s = VirtioSerial::new(BAR);
        s.cfg_write(0x04, 2, 0x06);
        s.cfg_write(0x86, 2, 0x8000);
        let mut wr = |s: &mut VirtioSerial, off: u64, v: u64| {
            assert!(s.mmio_write(BAR + off, 4, v, mem, msis))
        };
        wr(&mut s, 0x14, 1 | 2);
        wr(&mut s, 0x08, 0);
        wr(&mut s, 0x0c, F_MULTIPORT);
        wr(&mut s, 0x08, 1);
        wr(&mut s, 0x0c, 1);
        wr(&mut s, 0x14, 1 | 2 | 8);
        for q in 0..6u64 {
            wr(&mut s, 0x16, q);
            wr(&mut s, 0x18, 8);
            for (off, a) in [
                (0x20, ring(q)),
                (0x28, ring(q) + 0x1000),
                (0x30, ring(q) + 0x2000),
            ] {
                wr(&mut s, off, a);
                wr(&mut s, off + 4, 0);
            }
            wr(&mut s, 0x1a, q + 1);
            wr(&mut s, 0x1c, 1);
        }
        wr(&mut s, 0x14, 1 | 2 | 8 | 4);
        s
    }

    /// The control message the device put in buffer `k` of the control receive queue.
    fn message(mem: &PhysMem, k: u64) -> (u32, u16, u16, Vec<u8>) {
        let mut b = [0u8; 64];
        mem.read(0x8_0000 + 0x100 * k, &mut b).unwrap();
        let mut len = [0u8; 4];
        mem.read(ring(2) + 0x2004 + 8 * k + 4, &mut len).unwrap();
        let n = u32::from_le_bytes(len) as usize;
        (
            u32::from_le_bytes(b[0..4].try_into().unwrap()),
            u16::from_le_bytes(b[4..6].try_into().unwrap()),
            u16::from_le_bytes(b[6..8].try_into().unwrap()),
            b[8..n].to_vec(),
        )
    }

    #[test]
    fn the_agents_port_is_named_and_carries_bytes_both_ways() {
        let mem = PhysMem::flat(1 << 20);
        let mut msis = Msis(Vec::new());
        let mut s = set_up(&mem, &mut msis);
        assert_eq!(s.mmio_read(BAR + 0x2004, 4), Some(2), "max_nr_ports");
        // the driver's control receive buffers, then DEVICE_READY
        for k in 0..4u16 {
            descriptor(&mem, 2, k, 0x8_0000 + 0x100 * k as u64, 0x100, 2);
            avail(&mem, 2, k, k);
        }
        mem.write(0x9_0000, &control(0, DEVICE_READY, 1, &[]))
            .unwrap();
        descriptor(&mem, 3, 0, 0x9_0000, 8, 0);
        avail(&mem, 3, 0, 0);
        notify(&mut s, 3, &mem, &mut msis);
        assert_eq!(message(&mem, 0), (PORT, PORT_ADD, 0, vec![]));
        // the port is ready: its name, and the host's side open
        mem.write(0x9_0100, &control(PORT, PORT_READY, 1, &[]))
            .unwrap();
        descriptor(&mem, 3, 1, 0x9_0100, 8, 0);
        avail(&mem, 3, 1, 1);
        notify(&mut s, 3, &mem, &mut msis);
        assert_eq!(
            message(&mem, 1),
            (PORT, PORT_NAME, 1, AGENT_PORT.as_bytes().to_vec())
        );
        assert_eq!(message(&mem, 2), (PORT, PORT_OPEN, 1, vec![]));
        assert_eq!(used(&mem, 2), 3);
        // the guest opens it
        mem.write(0x9_0200, &control(PORT, PORT_OPEN, 1, &[]))
            .unwrap();
        descriptor(&mem, 3, 2, 0x9_0200, 8, 0);
        avail(&mem, 3, 2, 2);
        notify(&mut s, 3, &mem, &mut msis);
        assert!(s.open);
        // the page sends before a receive buffer: it waits, then goes in
        s.send(b"{\"execute\":\"guest-ping\"}\n", &mem, &mut msis);
        descriptor(&mem, 4, 0, 0xa_0000, 0x1000, 2);
        avail(&mem, 4, 0, 0);
        notify(&mut s, 4, &mem, &mut msis);
        let mut got = [0u8; 25];
        mem.read(0xa_0000, &mut got).unwrap();
        assert_eq!(&got, b"{\"execute\":\"guest-ping\"}\n");
        // the agent answers
        mem.write(0xb_0000, b"{\"return\":{}}\n").unwrap();
        descriptor(&mem, 5, 0, 0xb_0000, 14, 0);
        avail(&mem, 5, 0, 0);
        notify(&mut s, 5, &mem, &mut msis);
        assert_eq!(std::mem::take(&mut s.out), b"{\"return\":{}}\n");
    }
}
