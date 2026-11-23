//! The virtio console (virtio 1.2, 5.3), one port with its size: the guest's `hvc0`. What the guest writes to it goes
//! to the page's terminal; what the user types comes in through its receive queue; the terminal's columns and rows
//! are its configuration (`VIRTIO_CONSOLE_F_SIZE`), and a change is a configuration event, on which Linux resizes
//! `hvc0` (its window size, and SIGWINCH to the foreground process group). Without the multiport feature: one port,
//! no control queues.

use std::collections::VecDeque;

use super::{Event, Transport};
use crate::Msi;
use tm_memory::PhysMem;

const RECEIVEQ: usize = 0;
const TRANSMITQ: usize = 1;
const F_SIZE: u64 = 1 << 0;
/// The most input kept while the guest has no receive buffer.
const WAITING: usize = 64 * 1024;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct VirtioConsole {
    t: Transport,
    cols: u16,
    rows: u16,
    /// what the user typed and the guest has not taken
    input: VecDeque<u8>,
    /// what the guest wrote, for the page
    #[serde(skip)]
    pub out: Vec<u8>,
}

impl VirtioConsole {
    /// A console whose BAR is at `bar` until the guest moves it, of `cols` x `rows`.
    pub fn new(bar: u64, cols: u16, rows: u16) -> VirtioConsole {
        VirtioConsole {
            // device type 3, simple communication controller ("other")
            t: Transport::new(3, 0x07, 0x80, bar, F_SIZE, 2, 3),
            cols,
            rows,
            input: VecDeque::new(),
            out: Vec::new(),
        }
    }

    pub fn cfg_read(&self, reg: u32) -> u32 {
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

    /// The guest's driver takes input: its receive queue is set up.
    pub fn in_use(&self) -> bool {
        self.t.driver_ok() && self.t.ready(RECEIVEQ)
    }

    /// The configuration: cols, rows, max_nr_ports, emerg_wr.
    fn devcfg(&self) -> [u8; 12] {
        let mut c = [0u8; 12];
        c[0..2].copy_from_slice(&self.cols.to_le_bytes());
        c[2..4].copy_from_slice(&self.rows.to_le_bytes());
        c[4..8].copy_from_slice(&1u32.to_le_bytes());
        c
    }

    pub fn mmio_read(&mut self, pa: u64, size: u32) -> Option<u64> {
        let c = self.devcfg();
        self.t.mmio_read(pa, size, &c)
    }

    /// True if the access was the console's.
    pub fn mmio_write(
        &mut self,
        pa: u64,
        size: u32,
        v: u64,
        mem: &PhysMem,
        lapic: &mut dyn Msi,
    ) -> bool {
        if let Some(off) = self.t.devcfg_offset(pa) {
            // emerg_wr (offset 8): a character at any time
            if off == 8 {
                self.out.push(v as u8);
            }
            return true;
        }
        match self.t.mmio_write(pa, size, v) {
            None => false,
            Some(Event::Notify(q)) if q as usize == TRANSMITQ => {
                self.transmit(mem, lapic);
                true
            }
            Some(Event::Notify(_)) => {
                // new receive buffers: what waits goes in
                self.deliver(mem, lapic);
                true
            }
            Some(Event::Reset) => {
                self.input.clear();
                true
            }
            Some(Event::None) => true,
        }
    }

    /// The terminal's size changed: the driver is told.
    pub fn resize(&mut self, cols: u16, rows: u16, lapic: &mut dyn Msi) {
        if (cols, rows) == (self.cols, self.rows) || cols == 0 || rows == 0 {
            return;
        }
        self.cols = cols;
        self.rows = rows;
        if self.t.driver_ok() {
            self.t.config_changed(lapic);
        }
    }

    /// What the user typed.
    pub fn push_input(&mut self, bytes: &[u8], mem: &PhysMem, lapic: &mut dyn Msi) {
        for &b in bytes {
            if self.input.len() < WAITING {
                self.input.push_back(b);
            }
        }
        self.deliver(mem, lapic);
    }

    /// Fill the guest's receive buffers with what waits.
    fn deliver(&mut self, mem: &PhysMem, lapic: &mut dyn Msi) {
        let mut any = false;
        while !self.input.is_empty() {
            let Some(head) = self.t.pop(mem, RECEIVEQ) else {
                break;
            };
            let mut written = 0u32;
            for (addr, len, write) in self.t.chain(mem, RECEIVEQ, head) {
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
            self.t.push_used(mem, RECEIVEQ, head, written);
            any = true;
        }
        if any && self.t.wants_interrupt(mem, RECEIVEQ) {
            self.t.interrupt(RECEIVEQ, lapic);
        }
    }

    /// Take what the guest wrote.
    fn transmit(&mut self, mem: &PhysMem, lapic: &mut dyn Msi) {
        let mut any = false;
        while let Some(head) = self.t.pop(mem, TRANSMITQ) {
            for (addr, len, write) in self.t.chain(mem, TRANSMITQ, head) {
                if write {
                    continue;
                }
                let mut b = vec![0u8; len as usize];
                if mem.read(addr, &mut b).is_ok() {
                    self.out.extend_from_slice(&b);
                }
            }
            self.t.push_used(mem, TRANSMITQ, head, 0);
            any = true;
        }
        if any && self.t.wants_interrupt(mem, TRANSMITQ) {
            self.t.interrupt(TRANSMITQ, lapic);
        }
    }

    /// Take a saved state (Suspend), keeping what waits to go to the page.
    pub fn restore(&mut self, mut saved: VirtioConsole) {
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

    fn descriptor(mem: &PhysMem, at: u64, addr: u64, len: u32, flags: u16) {
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&addr.to_le_bytes());
        b[8..12].copy_from_slice(&len.to_le_bytes());
        b[12..14].copy_from_slice(&flags.to_le_bytes());
        mem.write(at, &b).unwrap();
    }

    fn avail(mem: &PhysMem, base: u64, idx: u16, head: u16) {
        mem.write(base + 0x1004 + 2 * (idx as u64 % 8), &head.to_le_bytes())
            .unwrap();
        mem.write(base + 0x1002, &(idx + 1).to_le_bytes()).unwrap();
    }

    /// A driver as Linux's: F_SIZE, two queues, the configuration's vector 2 (data 0x42).
    fn set_up(mem: &PhysMem, msis: &mut Msis) -> VirtioConsole {
        let mut c = VirtioConsole::new(BAR, 80, 24);
        c.cfg_write(0x04, 2, 0x06);
        c.cfg_write(0x86, 2, 0x8000);
        let mut wr = |c: &mut VirtioConsole, off: u64, v: u64| {
            assert!(c.mmio_write(BAR + off, 4, v, mem, msis))
        };
        wr(&mut c, 0x14, 1 | 2);
        wr(&mut c, 0x08, 0);
        wr(&mut c, 0x0c, F_SIZE);
        wr(&mut c, 0x08, 1);
        wr(&mut c, 0x0c, 1);
        wr(&mut c, 0x14, 1 | 2 | 8);
        wr(&mut c, 0x10, 2);
        for (q, base) in [(0u64, 0x1_0000u64), (1, 0x2_0000)] {
            wr(&mut c, 0x16, q);
            wr(&mut c, 0x18, 8);
            for (off, a) in [(0x20, base), (0x28, base + 0x1000), (0x30, base + 0x2000)] {
                wr(&mut c, off, a);
                wr(&mut c, off + 4, 0);
            }
            wr(&mut c, 0x1c, 1);
        }
        wr(&mut c, 0x14, 1 | 2 | 8 | 4);
        wr(&mut c, 0x4000 + 32 + 8, 0x42);
        wr(&mut c, 0x4000 + 32 + 12, 0);
        c
    }

    #[test]
    fn size_input_and_output() {
        let mem = PhysMem::flat(1 << 20);
        let mut msis = Msis(Vec::new());
        let mut c = set_up(&mem, &mut msis);
        assert_eq!(c.mmio_read(BAR + 0x2000, 4), Some(80 | 24 << 16));
        // the terminal grows: the configuration changes, its generation moves, the driver is told
        let generation = c.mmio_read(BAR + 0x15, 1).unwrap();
        c.resize(132, 43, &mut msis);
        assert_eq!(msis.0, [0x42]);
        assert_eq!(c.mmio_read(BAR + 0x2000, 4), Some(132 | 43 << 16));
        assert_ne!(c.mmio_read(BAR + 0x15, 1).unwrap(), generation);
        c.resize(132, 43, &mut msis);
        assert_eq!(msis.0.len(), 1, "the same size again: nothing");
        // typed before a receive buffer: it waits, then goes in
        assert!(c.in_use());
        c.push_input(b"ls\r", &mem, &mut msis);
        descriptor(&mem, 0x1_0000, 0x3_0000, 64, 2);
        avail(&mem, 0x1_0000, 0, 0);
        assert!(c.mmio_write(BAR + 0x3000, 2, 0, &mem, &mut msis));
        let mut got = [0u8; 3];
        mem.read(0x3_0000, &mut got).unwrap();
        assert_eq!(&got, b"ls\r");
        let mut used = [0u8; 8];
        mem.read(0x1_2004, &mut used).unwrap();
        assert_eq!(u32::from_le_bytes(used[4..8].try_into().unwrap()), 3);
        // the guest writes
        mem.write(0x4_0000, b"hello").unwrap();
        descriptor(&mem, 0x2_0000, 0x4_0000, 5, 0);
        avail(&mem, 0x2_0000, 0, 0);
        assert!(c.mmio_write(BAR + 0x3004, 2, 1, &mem, &mut msis));
        assert_eq!(std::mem::take(&mut c.out), b"hello");
    }
}
