//! The virtio network card (virtio 1.2, 5.1): one receive queue (0) and one transmit queue (1), the MAC address and
//! the link status in its configuration. Frames go out and come in whole: no checksum
//! offload, no segmentation offload, no mergeable receive buffers.
//!
//! What the guest sends is kept in the card's outbox until the host takes it ([`VirtioNet::take`]); `wake` tells the
//! host there is something. What arrives ([`VirtioNet::receive`]) goes into a buffer the guest made available; while
//! there is none, a few frames wait, and the rest are dropped, as a real card drops what it has no room for.

use std::collections::VecDeque;
use std::sync::Arc;

use super::{Event, Transport};
use crate::Msi;
use tm_memory::PhysMem;

const F_MAC: u64 = 1 << 5;
const F_STATUS: u64 = 1 << 16;
const S_LINK_UP: u16 = 1;
/// The header in front of every frame (struct virtio_net_hdr with num_buffers: the size with VERSION_1).
const HEADER: usize = 12;
const RX: usize = 0;
const TX: usize = 1;
/// The most frames kept for the host to take, and kept waiting for a receive buffer.
const OUTBOX: usize = 512;
const WAITING: usize = 64;
/// The largest frame carried (an Ethernet frame with a VLAN tag, without its checksum).
pub const MAX_FRAME: usize = 1518;

/// (a restored card's wake function, until the machine gives it its own)
pub(crate) fn no_wake() -> Arc<dyn Fn() + Send + Sync> {
    Arc::new(|| {})
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct VirtioNet {
    t: Transport,
    mac: [u8; 6],
    outbox: VecDeque<Vec<u8>>,
    waiting: VecDeque<Vec<u8>>,
    #[serde(skip, default = "crate::virtio::net::no_wake")]
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl VirtioNet {
    /// Take a saved state (Suspend), keeping this card's wake function.
    pub fn restore(&mut self, mut saved: VirtioNet) {
        saved.wake = self.wake.clone();
        *self = saved;
    }

    /// A card with address `mac`, its BAR at `bar` until the guest moves it; `wake` is called when the guest has sent
    /// frames.
    pub fn new(mac: [u8; 6], bar: u64, wake: Arc<dyn Fn() + Send + Sync>) -> VirtioNet {
        VirtioNet {
            t: Transport::new(1, 0x02, 0x00, bar, F_MAC | F_STATUS, 2, 3),
            mac,
            outbox: VecDeque::new(),
            waiting: VecDeque::new(),
            wake,
        }
    }

    pub fn mac(&self) -> [u8; 6] {
        self.mac
    }

    pub fn cfg_read(&mut self, reg: u32) -> u32 {
        self.t.cfg_read(reg)
    }
    /// The INTA pin's level (see `Transport::intx`).
    pub fn intx(&self) -> bool {
        self.t.intx()
    }
    /// The queues as they stand (see `Transport::describe`).
    pub fn describe(&self, mem: &PhysMem) -> String {
        self.t.describe(mem)
    }
    pub fn cfg_write(&mut self, reg: u32, size: u32, v: u32) {
        self.t.cfg_write(reg, size, v)
    }

    /// The configuration: the MAC address, the status (the link is up), one queue pair.
    fn devcfg(&self) -> [u8; 12] {
        let mut c = [0u8; 12];
        c[..6].copy_from_slice(&self.mac);
        c[6..8].copy_from_slice(&S_LINK_UP.to_le_bytes());
        c[8..10].copy_from_slice(&1u16.to_le_bytes());
        c[10..12].copy_from_slice(&1500u16.to_le_bytes());
        c
    }

    pub fn mmio_read(&mut self, pa: u64, size: u32) -> Option<u64> {
        let c = self.devcfg();
        self.t.mmio_read(pa, size, &c)
    }

    /// True if the access belonged to the card. A notification runs what it asks at once: the frames the guest sent
    /// go to the outbox; new receive buffers take the frames that were waiting for them.
    pub fn mmio_write(
        &mut self,
        pa: u64,
        size: u32,
        v: u64,
        mem: &PhysMem,
        lapic: &mut dyn Msi,
    ) -> bool {
        match self.t.mmio_write(pa, size, v) {
            None => false,
            Some(Event::Notify(q)) if q as usize == TX => {
                self.transmit(mem, lapic);
                true
            }
            Some(Event::Notify(_)) => {
                while let Some(frame) = self.waiting.pop_front() {
                    if !self.deliver(&frame, mem, lapic) {
                        self.waiting.push_front(frame);
                        break;
                    }
                }
                true
            }
            Some(Event::Reset) => {
                self.outbox.clear();
                self.waiting.clear();
                true
            }
            Some(Event::None) => true,
        }
    }

    /// Take the frames the guest made available in the transmit queue.
    fn transmit(&mut self, mem: &PhysMem, lapic: &mut dyn Msi) {
        let mut sent = false;
        let mut any = false;
        while let Some(head) = self.t.pop(mem, TX) {
            let mut bytes = Vec::new();
            for (a, l, device_writes) in self.t.chain(mem, TX, head) {
                if device_writes || bytes.len() + l as usize > HEADER + MAX_FRAME {
                    continue;
                }
                let at = bytes.len();
                bytes.resize(at + l as usize, 0);
                let _ = mem.read(a, &mut bytes[at..]);
            }
            self.t.push_used(mem, TX, head, 0);
            any = true;
            if bytes.len() > HEADER && self.outbox.len() < OUTBOX {
                self.outbox.push_back(bytes.split_off(HEADER));
                sent = true;
            }
        }
        if any && self.t.wants_interrupt(mem, TX) {
            self.t.interrupt(TX, lapic);
        }
        if sent {
            (self.wake)();
        }
    }

    /// The next frame the guest sent.
    pub fn take(&mut self) -> Option<Vec<u8>> {
        self.outbox.pop_front()
    }

    /// A frame for the guest: into a receive buffer, or waiting for one (dropped when too many wait or the card is
    /// not set up).
    pub fn receive(&mut self, frame: &[u8], mem: &PhysMem, lapic: &mut dyn Msi) {
        if frame.len() > MAX_FRAME || !self.t.driver_ok() {
            return;
        }
        if self.waiting.is_empty() && self.deliver(frame, mem, lapic) {
            return;
        }
        if self.waiting.len() < WAITING {
            self.waiting.push_back(frame.to_vec());
        }
    }

    /// Put a frame, after its header, into the next receive buffer. False: there is none.
    fn deliver(&mut self, frame: &[u8], mem: &PhysMem, lapic: &mut dyn Msi) -> bool {
        let Some(head) = self.t.pop(mem, RX) else {
            return false;
        };
        let mut header = [0u8; HEADER];
        // num_buffers: the frame takes one buffer
        header[10..12].copy_from_slice(&1u16.to_le_bytes());
        let mut rest = header.iter().copied().chain(frame.iter().copied());
        let mut written = 0u32;
        for (a, l, device_writes) in self.t.chain(mem, RX, head) {
            if !device_writes {
                continue;
            }
            let piece: Vec<u8> = rest.by_ref().take(l as usize).collect();
            if piece.is_empty() {
                break;
            }
            let _ = mem.write(a, &piece);
            written += piece.len() as u32;
        }
        // (a buffer too small for the frame gets what fits: the guest sees a cut frame and drops it)
        self.t.push_used(mem, RX, head, written);
        if self.t.wants_interrupt(mem, RX) {
            self.t.interrupt(RX, lapic);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct NoMsi;
    impl Msi for NoMsi {
        fn msi(&mut self, _: u32, _: u32) {}
    }

    const BAR: u64 = 0xc000_0000;

    fn descriptor(mem: &PhysMem, at: u64, addr: u64, len: u32, flags: u16, next: u16) {
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&addr.to_le_bytes());
        b[8..12].copy_from_slice(&len.to_le_bytes());
        b[12..14].copy_from_slice(&flags.to_le_bytes());
        b[14..16].copy_from_slice(&next.to_le_bytes());
        mem.write(at, &b).unwrap();
    }

    /// A driver sets the card up as Linux does: features, two queues, DRIVER_OK.
    fn set_up(mem: &PhysMem, wakes: &Arc<AtomicU32>) -> VirtioNet {
        let w = wakes.clone();
        let mut n = VirtioNet::new(
            [2, 0, 0, 0, 0, 7],
            BAR,
            Arc::new(move || {
                w.fetch_add(1, Ordering::SeqCst);
            }),
        );
        n.cfg_write(0x04, 2, 0x06);
        let mut wr = |off: u64, size: u32, v: u64| {
            assert!(n.mmio_write(BAR + off, size, v, mem, &mut NoMsi))
        };
        wr(0x14, 1, 1 | 2);
        wr(0x08, 4, 0);
        wr(0x0c, 4, (F_MAC | F_STATUS) as u64);
        wr(0x08, 4, 1);
        wr(0x0c, 4, 1);
        wr(0x14, 1, 1 | 2 | 8);
        for (q, base) in [(0u64, 0x1_0000u64), (1, 0x2_0000)] {
            wr(0x16, 2, q);
            wr(0x18, 2, 8);
            for (off, a) in [(0x20, base), (0x28, base + 0x1000), (0x30, base + 0x2000)] {
                wr(off, 4, a);
                wr(off + 4, 4, 0);
            }
            wr(0x1c, 2, 1);
        }
        wr(0x14, 1, 1 | 2 | 8 | 4);
        n
    }

    #[test]
    fn frames_go_out_and_come_in() {
        let mem = PhysMem::flat(1 << 20);
        let wakes = Arc::new(AtomicU32::new(0));
        let mut n = set_up(&mem, &wakes);
        assert_eq!(n.mmio_read(BAR + 0x2000, 4), Some(0x0000_0002));
        assert_eq!(n.mmio_read(BAR + 0x2006, 2), Some(S_LINK_UP as u64));
        // send: a header and a 60-byte frame in two descriptors
        descriptor(&mem, 0x2_0000, 0x3_0000, HEADER as u32, 1, 1);
        descriptor(&mem, 0x2_0010, 0x3_1000, 60, 0, 0);
        mem.write(0x3_1000, &[0xab; 60]).unwrap();
        mem.write(0x2_1004, &0u16.to_le_bytes()).unwrap();
        mem.write(0x2_1002, &1u16.to_le_bytes()).unwrap();
        assert!(n.mmio_write(BAR + 0x3000 + 4, 2, 1, &mem, &mut NoMsi));
        assert_eq!(n.take(), Some(vec![0xab; 60]));
        assert_eq!(n.take(), None);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        // receive before a buffer: it waits; a buffer comes (one descriptor, header and frame together)
        n.receive(&[0x11; 100], &mem, &mut NoMsi);
        descriptor(&mem, 0x1_0000, 0x4_0000, 1600, 2, 0);
        mem.write(0x1_1004, &0u16.to_le_bytes()).unwrap();
        mem.write(0x1_1002, &1u16.to_le_bytes()).unwrap();
        assert!(n.mmio_write(BAR + 0x3000, 2, 0, &mem, &mut NoMsi));
        let mut used = [0u8; 8];
        mem.read(0x1_2004, &mut used).unwrap();
        assert_eq!(
            u32::from_le_bytes(used[4..8].try_into().unwrap()),
            (HEADER + 100) as u32
        );
        let mut got = [0u8; HEADER + 100];
        mem.read(0x4_0000, &mut got).unwrap();
        assert_eq!(&got[HEADER..], &[0x11; 100]);
        assert_eq!(u16::from_le_bytes([got[10], got[11]]), 1, "num_buffers");
    }
}
